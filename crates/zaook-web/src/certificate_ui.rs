//! 证书库存、到期提醒、签发和部署，共用网站模块的站点数据。
use std::rc::Rc;

use nsh_base::{
    TableCellElement, table, table_body, table_cell, table_head, table_header, table_row, theme,
};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, field_group, inline_alert, kv_row, modal_frame, password_field,
        status_badge, text_field,
    },
    ui_layout::{
        action_group, empty_state, error_state, form_cell, form_grid, loading_state, page_shell,
        table_panel, td, td_muted, th, toolbar,
    },
    website_ui::{
        WebsiteItem, WebsiteListData,
        feedback::{chip_group, copyable, danger_confirm, data_row, head_row, pick_chip, with_tip},
    },
};

const API: &str = "/api/v1/certificates";

#[derive(Deserialize, PartialEq)]
struct CertItem {
    id: i64,
    name: String,
    path: String,
    subject: String,
    issuer: String,
    primary_domain: String,
    san_domains: Vec<String>,
    key_type: String,
    source: String,
    discovered: bool,
    managed: bool,
    has_key: bool,
    auto_renew: bool,
    valid_from: i64,
    valid_to: i64,
    days_left: i64,
    status: String,
    website_ids: Vec<i64>,
    created_at: i64,
}

impl CertItem {
    fn source_badge(&self) -> View {
        let (label, tone) = match self.source.as_str() {
            "acme" => (t!("certificate.acme"), Tone::Info),
            "selfsigned" => (t!("certificate.selfsigned"), Tone::Info),
            _ if self.discovered => (t!("certificate.local"), Tone::Info),
            "upload" => (t!("certificate.manual"), Tone::Info),
            _ => (t!("common.unknown"), Tone::Muted),
        };
        status_badge(label, move || tone)
    }
    fn renewable(&self) -> bool {
        self.managed || self.source == "acme"
    }
    fn deletable(&self) -> bool {
        self.managed || (self.source == "acme" && !self.discovered)
    }
    fn auto_label(&self) -> String {
        if !self.renewable() {
            t!("certificate.manual_renew")
        } else if self.auto_renew {
            t!("certificate.auto_on")
        } else {
            t!("certificate.auto_off")
        }
    }
    fn validity(&self) -> String {
        format!(
            "{} – {}",
            fmt_date(self.valid_from),
            fmt_date(self.valid_to)
        )
    }
    fn san(&self) -> String {
        if self.san_domains.is_empty() {
            t!("common.unknown")
        } else {
            self.san_domains.join(", ")
        }
    }
    fn badge(&self) -> View {
        let (label, tone) = match self.status.as_str() {
            "expired" => (t!("certificate.expired"), Tone::Danger),
            "expiring" => (t!("certificate.expiring"), Tone::Warning),
            "ok" => (t!("certificate.valid"), Tone::Success),
            _ => (t!("common.unknown"), Tone::Muted),
        };
        let caption = if matches!(tone, Tone::Danger | Tone::Muted) {
            label
        } else {
            let days = if self.days_left == 0 {
                t!("certificate.expires_today")
            } else {
                t!("certificate.days_left", days = self.days_left)
            };
            format!("{label} · {days}")
        };
        status_badge(caption, move || tone)
    }
    fn key_badge(&self) -> View {
        if self.key_type.is_empty() {
            status_badge(t!("common.unknown"), || Tone::Muted)
        } else {
            status_badge(self.key_type.clone(), || Tone::Info)
        }
    }
    fn auto_badge(&self) -> View {
        let label = self.auto_label();
        let tone = if !self.renewable() {
            Tone::Info
        } else if self.auto_renew {
            Tone::Success
        } else {
            Tone::Danger
        };
        status_badge(label, move || tone)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct AcmeAccount {
    id: i64,
    name: String,
    directory_url: String,
    email: String,
    account_url: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct DnsAccount {
    id: i64,
    name: String,
    provider: String,
    has_credentials: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct AcmeOrder {
    id: i64,
    name: String,
    challenge: String,
    status: String,
    detail: String,
}

#[derive(Deserialize)]
struct OpenSsl {
    available: bool,
    version: String,
}
#[derive(Deserialize)]
struct Inventory {
    openssl: OpenSsl,
    issue_dir: String,
    items: Vec<CertItem>,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Issue,
    Upload,
    Acme,
    Details(Rc<CertItem>),
    Bind(Rc<CertItem>),
    Renew(Rc<CertItem>),
    Auto(Rc<CertItem>),
    Delete(Rc<CertItem>),
    DeleteAcmeAccount(i64, String),
    DeleteDnsAccount(i64, String),
}

impl Dialog {
    fn title(&self) -> String {
        match self {
            Self::Issue => t!("certificate.issue"),
            Self::Upload => t!("certificate.upload"),
            Self::Acme => t!("certificate.acme_title"),
            Self::Details(_) => t!("certificate.details"),
            Self::Bind(_) => t!("certificate.bind"),
            Self::Renew(_) => t!("certificate.renew"),
            Self::Auto(c) if c.auto_renew => t!("certificate.auto_disable"),
            Self::Auto(_) => t!("certificate.auto_enable"),
            Self::Delete(_) => t!("certificate.delete_title"),
            Self::DeleteAcmeAccount(..) => t!("certificate.acme_delete_account_title"),
            Self::DeleteDnsAccount(..) => t!("certificate.acme_delete_dns_title"),
        }
    }

    fn account_deletion(&self) -> bool {
        matches!(
            self,
            Self::DeleteAcmeAccount(..) | Self::DeleteDnsAccount(..)
        )
    }

    fn success(&self) -> String {
        let key = match self {
            Self::Issue => "infra5_cert_issued",
            Self::Upload => "infra5_cert_uploaded",
            Self::Bind(_) => "infra5_cert_bound",
            Self::Renew(_) => "infra5_cert_renewed",
            Self::Auto(c) if c.auto_renew => "infra5_cert_auto_disabled",
            Self::Auto(_) => "infra5_cert_auto_enabled",
            Self::Delete(_) => "infra5_cert_deleted",
            Self::DeleteAcmeAccount(..) => "infra5_cert_acme_deleted",
            Self::DeleteDnsAccount(..) => "infra5_cert_dns_deleted",
            _ => unreachable!("dialog uses a different submit handler"),
        };
        t!(key)
    }
}

#[derive(Clone, Copy)]
struct State {
    manage: bool,
    items: Signal<Vec<Rc<CertItem>>>,
    sites: Signal<Vec<WebsiteItem>>,
    site_error: Signal<Option<String>>,
    openssl: Signal<Option<String>>,
    ca_path: Signal<String>,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    dialog: Signal<Option<Dialog>>,
    name: Signal<String>,
    primary: Signal<String>,
    san: Signal<String>,
    days: Signal<String>,
    algorithm: Signal<String>,
    cert: Signal<String>,
    key: Signal<String>,
    site_id: Signal<Option<i64>>,
    busy: Signal<bool>,
    form_error: Signal<Option<String>>,
    acme_accounts: Signal<Vec<Rc<AcmeAccount>>>,
    dns_accounts: Signal<Vec<Rc<DnsAccount>>>,
    acme_orders: Signal<Vec<AcmeOrder>>,
    acme_account_id: Signal<Option<i64>>,
    dns_account_id: Signal<Option<i64>>,
    challenge: Signal<String>,
    acme_account_name: Signal<String>,
    acme_account_dir: Signal<String>,
    acme_account_email: Signal<String>,
    dns_name: Signal<String>,
    dns_provider: Signal<String>,
    dns_credentials: Signal<String>,
    acme_loading: Signal<bool>,
    acme_load_error: Signal<Option<String>>,
    acme_error: Signal<Option<String>>,
    acme_notice: Signal<Option<String>>,
}

fn parse_domains(primary: &str, san: &str) -> Result<Vec<String>, String> {
    let primary = primary.trim().to_ascii_lowercase();
    if primary.is_empty() {
        return Err(t!("certificate.err_domains"));
    }
    let mut names = vec![primary];
    for s in san
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .filter(|s| !s.is_empty())
    {
        let domain = s.to_ascii_lowercase();
        if !names.contains(&domain) {
            names.push(domain);
        }
    }
    if names.len() > 20 {
        return Err(t!("certificate.err_domains"));
    }
    Ok(names)
}

impl State {
    fn new() -> Self {
        let role = crate::auth_signals().and_then(|auth| auth.role.get_untracked());
        let state = Self {
            manage: matches!(role.as_deref(), Some("admin" | "operator")),
            items: signal(Vec::new()),
            sites: signal(Vec::new()),
            site_error: signal(None),
            openssl: signal(None),
            ca_path: signal(String::new()),
            loading: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            name: signal(String::new()),
            primary: signal(String::new()),
            san: signal(String::new()),
            days: signal("365".into()),
            algorithm: signal("RSA2048".into()),
            cert: signal(String::new()),
            key: signal(String::new()),
            site_id: signal(None),
            busy: signal(false),
            form_error: signal(None),
            acme_accounts: signal(Vec::new()),
            dns_accounts: signal(Vec::new()),
            acme_orders: signal(Vec::new()),
            acme_account_id: signal(None),
            dns_account_id: signal(None),
            challenge: signal("http-01".into()),
            acme_account_name: signal(String::new()),
            acme_account_dir: signal(String::new()),
            acme_account_email: signal(String::new()),
            dns_name: signal(String::new()),
            dns_provider: signal("cloudflare".into()),
            dns_credentials: signal(String::new()),
            acme_loading: signal(false),
            acme_load_error: signal(None),
            acme_error: signal(None),
            acme_notice: signal(None),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        crate::command_ui::bridge_plain(state.acme_notice, Tone::Success);
        state
    }
    fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<Inventory>(API).await {
                Ok(data) => {
                    self.openssl
                        .set(data.openssl.available.then_some(data.openssl.version));
                    self.ca_path
                        .set(format!("{}/.zaook-ssl/ca/ca.crt", data.issue_dir));
                    self.site_error.set(None);
                    if !data.items.is_empty() {
                        match crate::api_get_authed::<WebsiteListData>("/api/v1/websites").await {
                            Ok(sites) => self.sites.set(sites.items),
                            Err(e) => {
                                self.sites.set(Vec::new());
                                self.site_error.set(Some(e));
                            }
                        }
                    }
                    self.items
                        .set(data.items.into_iter().map(Rc::new).collect());
                }
                Err(e) => self.error.set(Some(e)),
            }
            self.loading.set(false);
        });
    }

    fn site_names(self, item: &CertItem) -> String {
        if item.website_ids.is_empty() {
            return t!("certificate.no_sites");
        }
        self.sites.with(|sites| {
            item.website_ids
                .iter()
                .map(|id| {
                    sites
                        .iter()
                        .find(|s| s.id == *id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| format!("#{id}"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
    }

    fn open(self, dialog: Dialog) {
        self.form_error.set(None);
        if dialog.account_deletion() {
            self.acme_error.set(None);
            self.acme_notice.set(None);
            self.dialog.set(Some(dialog));
            return;
        }
        self.notice.set(None);
        self.name.set(String::new());
        self.primary.set(String::new());
        self.san.set(String::new());
        self.days.set("365".into());
        self.algorithm.set("RSA2048".into());
        self.site_id.set(None);
        self.acme_error.set(None);
        self.acme_notice.set(None);
        if matches!(dialog, Dialog::Acme) {
            self.acme_account_name.set(String::new());
            self.acme_account_dir.set(String::new());
            self.acme_account_email.set(String::new());
            self.dns_name.set(String::new());
            self.dns_credentials.set(String::new());
            self.challenge.set("http-01".into());
            self.load_acme();
        }
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.key.set(String::new());
            self.cert.set(String::new());
            self.dns_credentials.set(String::new());
            self.dialog.set(None);
        }
    }

    fn create_body(self, upload: bool) -> Result<Value, String> {
        let name = self.name.get_untracked().trim().to_ascii_lowercase();
        if !(2..=32).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(t!("certificate.err_name"));
        }
        if upload {
            let cert = self.cert.get_untracked();
            let key = self.key.get_untracked();
            if cert.trim().is_empty() || key.trim().is_empty() {
                return Err(t!("certificate.err_pem"));
            }
            Ok(json!({"name":name,"cert_pem":cert,"key_pem":key}))
        } else {
            let domains = parse_domains(&self.primary.get_untracked(), &self.san.get_untracked())?;
            let days = self
                .days
                .get_untracked()
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|v| (1..=3650).contains(v))
                .ok_or_else(|| t!("certificate.err_days"))?;
            Ok(
                json!({"name":name,"domains":domains,"days":days,"key_type":self.algorithm.get_untracked()}),
            )
        }
    }

    fn acme_disabled(self) -> bool {
        self.busy.get() || self.acme_loading.get()
    }

    fn load_acme(self) {
        if self.acme_loading.get_untracked() {
            return;
        }
        self.acme_loading.set(true);
        self.acme_load_error.set(None);
        spawn(async move {
            let accounts =
                crate::api_get_authed::<Vec<AcmeAccount>>("/api/v1/certificates/acme/accounts")
                    .await;
            let dns =
                crate::api_get_authed::<Vec<DnsAccount>>("/api/v1/certificates/acme/dns-accounts")
                    .await;
            let orders = crate::api_get_authed::<Vec<AcmeOrder>>(
                "/api/v1/certificates/acme/orders?limit=20",
            )
            .await;
            match (accounts, dns, orders) {
                (Ok(accounts), Ok(dns), Ok(orders)) => {
                    let first_account = accounts.first().map(|a| a.id);
                    let first_dns = dns.first().map(|d| d.id);
                    let account_still_valid = self
                        .acme_account_id
                        .get_untracked()
                        .is_some_and(|id| accounts.iter().any(|a| a.id == id));
                    let dns_still_valid = self
                        .dns_account_id
                        .get_untracked()
                        .is_some_and(|id| dns.iter().any(|d| d.id == id));
                    self.acme_accounts
                        .set(accounts.into_iter().map(Rc::new).collect());
                    self.dns_accounts
                        .set(dns.into_iter().map(Rc::new).collect());
                    self.acme_orders.set(orders);
                    if !account_still_valid {
                        self.acme_account_id.set(first_account);
                    }
                    if !dns_still_valid {
                        self.dns_account_id.set(first_dns);
                    }
                }
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                    self.acme_load_error.set(Some(e))
                }
            }
            self.acme_loading.set(false);
        });
    }

    fn create_acme_account(self) {
        if self.acme_disabled() {
            return;
        }
        self.acme_notice.set(None);
        let name = self.acme_account_name.get_untracked().trim().to_string();
        let directory_url = self.acme_account_dir.get_untracked().trim().to_string();
        let email = self.acme_account_email.get_untracked().trim().to_string();
        if name.len() < 2 {
            self.acme_error
                .set(Some(t!("certificate.acme_err_account").to_string()));
            return;
        }
        self.busy.set(true);
        self.acme_error.set(None);
        spawn(async move {
            let result = crate::api_post_ok_authed(
                "/api/v1/certificates/acme/accounts",
                &json!({"name": name, "directory_url": directory_url, "email": email}),
            )
            .await;
            match result {
                Ok(()) => {
                    self.acme_account_name.set(String::new());
                    self.acme_account_dir.set(String::new());
                    self.acme_account_email.set(String::new());
                    self.acme_notice.set(Some(t!("infra5_cert_acme_added")));
                    self.load_acme();
                }
                Err(e) => self.acme_error.set(Some(e)),
            }
            self.busy.set(false);
        });
    }

    fn create_dns_account(self) {
        if self.acme_disabled() {
            return;
        }
        self.acme_notice.set(None);
        let name = self.dns_name.get_untracked().trim().to_string();
        let provider = self.dns_provider.get_untracked();
        let raw = self.dns_credentials.get_untracked();
        let credentials: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => {
                self.acme_error
                    .set(Some(t!("certificate.acme_err_credentials").to_string()));
                return;
            }
        };
        if name.len() < 2 {
            self.acme_error
                .set(Some(t!("certificate.acme_err_dns_account").to_string()));
            return;
        }
        self.busy.set(true);
        self.acme_error.set(None);
        spawn(async move {
            let result = crate::api_post_ok_authed(
                "/api/v1/certificates/acme/dns-accounts",
                &json!({"name": name, "provider": provider, "credentials": credentials}),
            )
            .await;
            match result {
                Ok(()) => {
                    self.dns_name.set(String::new());
                    self.dns_credentials.set(String::new());
                    self.acme_notice.set(Some(t!("infra5_cert_dns_added")));
                    self.load_acme();
                }
                Err(e) => self.acme_error.set(Some(e)),
            }
            self.busy.set(false);
        });
    }

    fn acme_body(self) -> Result<Value, String> {
        let name = self.name.get_untracked().trim().to_ascii_lowercase();
        if !(2..=32).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(t!("certificate.err_name"));
        }
        let domains = parse_domains(&self.primary.get_untracked(), &self.san.get_untracked())?;
        let account_id = self
            .acme_account_id
            .get_untracked()
            .ok_or_else(|| t!("certificate.acme_choose_account").to_string())?;
        let challenge = self.challenge.get_untracked();
        if challenge == "dns-01" && self.dns_account_id.get_untracked().is_none() {
            return Err(t!("certificate.acme_choose_dns").to_string());
        }
        Ok(json!({
            "name": name,
            "domains": domains,
            "account_id": account_id,
            "challenge": challenge,
            "dns_account_id": if challenge == "dns-01" { self.dns_account_id.get_untracked() } else { None },
        }))
    }

    fn submit_acme(self) {
        if self.acme_disabled() {
            return;
        }
        self.acme_notice.set(None);
        let body = match self.acme_body() {
            Ok(body) => body,
            Err(e) => {
                self.acme_error.set(Some(e));
                return;
            }
        };
        self.busy.set(true);
        self.acme_error.set(None);
        spawn(async move {
            let result = crate::api_post_ok_authed("/api/v1/certificates/acme/issue", &body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.acme_notice.set(Some(t!("certificate.acme_success")));
                    self.load();
                    self.load_acme();
                }
                Err(e) => self.acme_error.set(Some(e)),
            }
        });
    }

    async fn send(self, dialog: Dialog) -> Result<(), String> {
        match dialog {
            Dialog::Issue => {
                crate::api_post_ok_authed(&format!("{API}/self-signed"), &self.create_body(false)?)
                    .await
            }
            Dialog::Upload => {
                crate::api_post_ok_authed(&format!("{API}/upload"), &self.create_body(true)?).await
            }
            Dialog::Bind(c) => {
                let id = self
                    .site_id
                    .get_untracked()
                    .ok_or_else(|| t!("certificate.choose_site"))?;
                crate::api_post_ok_authed(
                    &format!("{API}/{}/bind", c.id),
                    &json!({"website_id":id}),
                )
                .await
            }
            Dialog::Renew(c) => {
                crate::api_post_ok_authed(&format!("{API}/{}/renew", c.id), &json!({})).await
            }
            Dialog::Auto(c) => crate::api_put_authed::<Value>(
                &format!("{API}/{}/auto-renew", c.id),
                &json!({"auto_renew":!c.auto_renew}),
            )
            .await
            .map(|_| ()),
            Dialog::Delete(c) => crate::api_delete_ok_authed(&format!("{API}/{}", c.id)).await,
            Dialog::DeleteAcmeAccount(id, _) => {
                crate::api_delete_ok_authed(&format!("{API}/acme/accounts/{id}")).await
            }
            Dialog::DeleteDnsAccount(id, _) => {
                crate::api_delete_ok_authed(&format!("{API}/acme/dns-accounts/{id}")).await
            }
            Dialog::Details(_) => unreachable!("read-only dialog"),
            Dialog::Acme => unreachable!("ACME dialog has its own actions"),
        }
    }

    fn submit(self, dialog: Dialog) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.form_error.set(None);
        let account_deleted = dialog.account_deletion();
        let message = dialog.success();
        spawn(async move {
            let result = self.send(dialog).await;
            self.busy.set(false);
            match result {
                Ok(()) if account_deleted => {
                    self.dialog.set(Some(Dialog::Acme));
                    self.acme_notice.set(Some(message));
                    self.load_acme();
                }
                Ok(()) => {
                    self.close();
                    self.notice.set(Some(message));
                    self.load();
                }
                Err(e) => self.form_error.set(Some(e)),
            }
        });
    }
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn fmt_date(ts: i64) -> String {
    let (y, m, d) = civil_from_days(ts.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn certificate_page() -> impl IntoElement {
    let state = State::new();
    state.load();
    page_view(state)
}

fn page_view(state: State) -> impl IntoElement {
    let busy = move || state.loading.get() || state.busy.get();
    let mut actions = action_group().max_w_full().child(button_secondary_state(
        move || {
            if state.loading.get() {
                t!("certificate.loading")
            } else {
                t!("common.refresh")
            }
        },
        busy,
        move || {
            state.notice.set(None);
            state.load();
        },
    ));
    if state.manage {
        actions = actions
            .child(button_secondary_state(
                t!("certificate.upload"),
                busy,
                move || state.open(Dialog::Upload),
            ))
            .child(button_secondary_state(
                t!("certificate.acme_issue"),
                busy,
                move || state.open(Dialog::Acme),
            ))
            .child(button_primary_state(
                t!("certificate.issue"),
                busy,
                move || state.open(Dialog::Issue),
            ));
    }
    let summary = dynamic(move || {
        let (total, valid, expiring, expired) = state.items.with(|items| {
            items.iter().fold(
                (items.len(), 0usize, 0usize, 0usize),
                |(total, valid, expiring, expired), item| match item.status.as_str() {
                    "expired" => (total, valid, expiring, expired + 1),
                    "expiring" => (total, valid, expiring + 1, expired),
                    "ok" => (total, valid + 1, expiring, expired),
                    _ => (total, valid, expiring, expired),
                },
            )
        });
        let mut row = action_group()
            .child(status_badge(t!("certificate.count", count = total), || {
                Tone::Info
            }))
            .child(status_badge(
                format!("{} {valid}", t!("certificate.valid")),
                move || {
                    if valid > 0 {
                        Tone::Success
                    } else {
                        Tone::Muted
                    }
                },
            ))
            .child(status_badge(
                format!("{} {expiring}", t!("certificate.expiring")),
                move || {
                    if expiring > 0 {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    }
                },
            ))
            .child(status_badge(
                format!("{} {expired}", t!("certificate.expired")),
                move || {
                    if expired > 0 {
                        Tone::Danger
                    } else {
                        Tone::Muted
                    }
                },
            ));
        let unknown = total - valid - expiring - expired;
        if unknown > 0 {
            row = row.child(status_badge(
                format!("{} {unknown}", t!("common.unknown")),
                || Tone::Muted,
            ));
        }
        if let Some(version) = state.openssl.get() {
            row = row.child(status_badge(
                version
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" "),
                || Tone::Info,
            ));
        }
        row
    });
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(toolbar(summary, actions))
        .child(dynamic(move || state.error.get().map(error_state)))
        .child(dynamic(move || {
            state
                .notice
                .get()
                .map(|message| inline_alert(message, || Tone::Success))
        }))
        .child(when(
            move || {
                !state.loading.get() && state.error.get().is_none() && state.openssl.get().is_none()
            },
            move || inline_alert(t!("certificate.openssl_missing"), || Tone::Warning),
        ))
        .child(dynamic(move || {
            let (soon, expired) = state.items.with(|items| {
                items
                    .iter()
                    .fold((0, 0), |(soon, expired), item| match item.status.as_str() {
                        "expired" => (soon, expired + 1),
                        "expiring" => (soon + 1, expired),
                        _ => (soon, expired),
                    })
            });
            (soon + expired > 0).then(|| {
                inline_alert(
                    t!("certificate.reminder", soon = soon, expired = expired),
                    move || {
                        if expired > 0 {
                            Tone::Danger
                        } else {
                            Tone::Warning
                        }
                    },
                )
            })
        }))
        .child(dynamic(move || inventory_table(state)));
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| modal(state, dialog))
        }))
}

fn column() -> TableCellElement {
    table_cell()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(4.0))
}

fn inventory_table(state: State) -> View {
    if state.loading.get() {
        return loading_state(t!("certificate.loading"));
    }
    let narrow = window().width.0 < 1000.0;
    state.items.with(|items| {
        if items.is_empty() {
            if state.error.get().is_some() {
                return view();
            }
            let action = state.manage.then(|| {
                action_group()
                    .child(button_primary_state(
                        t!("certificate.issue"),
                        move || state.loading.get(),
                        move || state.open(Dialog::Issue),
                    ))
                    .child(button_secondary(t!("certificate.upload"), move || {
                        state.open(Dialog::Upload)
                    }))
                    .child(button_secondary(t!("certificate.acme_issue"), move || {
                        state.open(Dialog::Acme)
                    }))
                    .into_element()
            });
            return table_panel().child(empty_state(
                t!("certificate.empty_title"),
                Some(t!("certificate.empty_desc")),
                action,
            ));
        }
        let header = (!narrow).then(|| {
            table_header().child(
                head_row().children(
                    [
                        t!("certificate.col_domains"),
                        t!("certificate.col_issuer"),
                        t!("certificate.col_validity"),
                        t!("certificate.col_sites"),
                    ]
                    .into_iter()
                    .map(|title| table_head().flex_1().min_w(px(0.0)).child(th(title))),
                ),
            )
        });
        table_panel().child(
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .children(header)
                .child(
                    table_body().children(items.iter().map(|item| cert_row(state, item, narrow))),
                ),
        )
    })
}

fn cert_row(state: State, item: &Rc<CertItem>, narrow: bool) -> impl IntoElement {
    let field = |label: String| {
        if narrow {
            table_cell()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .items_start()
                .gap(px(3.0))
                .child(th(label))
        } else {
            column()
        }
    };
    let site_names = state.site_names(item);
    let data = table_row()
        .w_full()
        .min_w(px(0.0))
        .when(narrow, |v| v.flex_col())
        .when(!narrow, |v| v.flex_row())
        .gap(px(12.0))
        .child(
            field(t!("certificate.col_domains"))
                .child(copyable(
                    td(item.primary_domain.clone()),
                    t!("certificate.primary"),
                    item.primary_domain.clone(),
                ))
                .child(with_tip(td_muted(item.san()), item.san())),
        )
        .child(
            field(t!("certificate.col_issuer"))
                .child(
                    action_group()
                        .child(item.source_badge())
                        .child(item.key_badge()),
                )
                .child(with_tip(td_muted(item.issuer.clone()), item.issuer.clone())),
        )
        .child(
            field(t!("certificate.col_validity"))
                .child(td(item.validity()))
                .child(item.badge()),
        )
        .child(
            field(t!("certificate.col_sites"))
                .child(with_tip(td(site_names.clone()), site_names))
                .child(with_tip(td_muted(item.name.clone()), item.name.clone())),
        );
    let details = item.clone();
    let busy = move || state.loading.get() || state.busy.get();
    let mut actions = action_group().max_w_full().child(button_secondary_state(
        t!("certificate.details"),
        busy,
        move || state.open(Dialog::Details(details.clone())),
    ));
    if state.manage && item.renewable() {
        let auto = Dialog::Auto(item.clone());
        let label = auto.title();
        let open = move || state.open(auto.clone());
        actions = if item.auto_renew {
            actions.child(button_danger_outline(label, busy, open))
        } else {
            actions.child(button_secondary_state(label, busy, open))
        };
        let c = item.clone();
        actions = actions.child(button_secondary_state(
            t!("certificate.renew"),
            busy,
            move || state.open(Dialog::Renew(c.clone())),
        ));
    }
    if state.manage {
        let c = item.clone();
        let disabled = !item.has_key || item.status == "expired";
        actions = actions.child(button_secondary_state(
            t!("certificate.bind"),
            move || disabled || busy(),
            move || state.open(Dialog::Bind(c.clone())),
        ));
        if item.deletable() {
            let c = item.clone();
            let bound = !c.website_ids.is_empty();
            actions = actions.child(button_danger_outline(
                t!("certificate.delete"),
                move || bound || busy(),
                move || state.open(Dialog::Delete(c.clone())),
            ));
        }
    }
    data_row()
        .flex_col()
        .items_start()
        .child(data)
        .child(toolbar(item.auto_badge(), actions))
}

fn editor(state: State, upload: bool) -> View {
    let name = field_group(
        t!("certificate.name"),
        text_field(t!("certificate.name_hint"), state.name, move |s| {
            state.name.set(s)
        }),
        None,
    );
    let form = view().w_full().flex_col().gap(px(12.0));
    if upload {
        return form
            .child(name)
            .child(field_group(
                t!("certificate.cert_pem"),
                text_field(t!("certificate.cert_hint"), state.cert, move |s| {
                    state.cert.set(s)
                })
                .multiline(true)
                .h(px(110.0))
                .readonly(move || state.busy.get()),
                None,
            ))
            .child(field_group(
                t!("certificate.key_pem"),
                password_field(t!("certificate.key_hint"), state.key, move |s| {
                    state.key.set(s)
                })
                .multiline(true)
                .h(px(84.0))
                .readonly(move || state.busy.get()),
                None,
            ))
            .child(inline_alert(t!("certificate.upload_hint"), || {
                Tone::Warning
            }));
    }
    let types = chip_group().children(
        ["RSA2048", "RSA3072", "RSA4096", "EC256", "EC384"]
            .into_iter()
            .map(|alg| {
                pick_chip(
                    alg.to_string(),
                    move || state.algorithm.with(|s| s == alg),
                    move || state.algorithm.set(alg.into()),
                )
            }),
    );
    form.child(
        form_grid()
            .child(form_cell(name))
            .child(form_cell(field_group(
                t!("certificate.field_days"),
                text_field("365".into(), state.days, move |s| state.days.set(s)),
                Some(t!("certificate.field_days_hint")),
            ))),
    )
    .child(field_group(
        t!("certificate.primary"),
        text_field(t!("certificate.primary_hint"), state.primary, move |s| {
            state.primary.set(s)
        }),
        None,
    ))
    .child(field_group(
        t!("certificate.san"),
        text_field(t!("certificate.san_hint"), state.san, move |s| {
            state.san.set(s)
        }),
        Some(t!("certificate.domains_hint")),
    ))
    .child(field_group(t!("certificate.algorithm"), types, None))
    .child(inline_alert(t!("certificate.issue_hint"), || Tone::Warning))
}

fn badge_kv_row(label: String, badge: View) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            text(label)
                .flex_none()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(badge)
}

fn details(state: State, c: &CertItem) -> View {
    let row_tip = |label: String, value: String| {
        let text_tip = value.clone();
        with_tip(kv_row(label, value), text_tip)
    };
    let copy_row =
        |label: String, value: String| copyable(kv_row(label.clone(), value.clone()), label, value);
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(toolbar(
            with_tip(td(c.name.clone()), c.name.clone()),
            c.badge(),
        ))
        .child(copy_row(t!("infra5_id"), c.id.to_string()))
        .child(copy_row(
            t!("certificate.primary"),
            c.primary_domain.clone(),
        ))
        .child(if c.san_domains.is_empty() {
            kv_row(t!("certificate.san"), t!("common.unknown"))
        } else {
            copy_row(t!("certificate.san"), c.san())
        })
        .child(row_tip(t!("certificate.subject"), c.subject.clone()))
        .child(row_tip(t!("certificate.issuer"), c.issuer.clone()))
        .child(badge_kv_row(t!("certificate.source"), c.source_badge()))
        .child(badge_kv_row(t!("certificate.algorithm"), c.key_badge()))
        .child(row_tip(t!("certificate.col_validity"), c.validity()))
        .child(row_tip(t!("certificate.created"), fmt_date(c.created_at)))
        .child(row_tip(t!("certificate.col_sites"), state.site_names(c)))
        .child(badge_kv_row(t!("certificate.auto"), c.auto_badge()))
        .child(copy_row(t!("certificate.path"), c.path.clone()));
    if c.managed {
        body = body
            .child(copy_row(t!("certificate.root"), state.ca_path.get()))
            .child(td_muted(t!("certificate.ca_hint")));
        if !c.website_ids.is_empty() {
            body = body.child(td_muted(t!("certificate.in_use")));
        }
    } else if c.deletable() && !c.website_ids.is_empty() {
        body = body.child(td_muted(t!("certificate.in_use")));
    }
    if !c.has_key {
        body = body.child(inline_alert(t!("certificate.no_key"), || Tone::Warning));
    }
    body
}

fn bind_form(state: State, c: &CertItem) -> View {
    let primary = c.primary_domain.clone();
    let san = c.san();
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(with_tip(
            kv_row(t!("certificate.primary"), primary.clone()),
            primary,
        ))
        .child(with_tip(kv_row(t!("certificate.san"), san.clone()), san))
        .child(inline_alert(t!("certificate.bind_hint"), || Tone::Warning));
    if let Some(error) = state.site_error.get() {
        return body.child(error_state(error));
    }
    state.sites.with(|sites| {
        let available: Vec<_> = sites
            .iter()
            .filter(|s| s.enabled && !c.website_ids.contains(&s.id))
            .collect();
        if available.is_empty() {
            body = body.child(empty_state(
                t!("certificate.bind_target"),
                Some(t!("certificate.no_available")),
                None,
            ));
        } else {
            body = body.child(th(t!("certificate.bind_target")));
            for site in available {
                let id = site.id;
                let domains = site.domains.join(", ");
                body = body.child(toolbar(
                    pick_chip(
                        site.name.clone(),
                        move || state.site_id.get() == Some(id),
                        move || state.site_id.set(Some(id)),
                    ),
                    copyable(
                        td_muted(domains.clone()),
                        t!("website.col_domains"),
                        domains,
                    ),
                ));
            }
        }
        body
    })
}

fn acme_order_status(status: &str) -> (String, Tone) {
    match status {
        "valid" => (t!("infra2_acme_valid"), Tone::Success),
        "failed" | "invalid" => (t!("infra2_acme_failed"), Tone::Danger),
        "processing" | "pending" => (t!("infra2_acme_processing"), Tone::Warning),
        _ => (t!("infra2_acme_unknown"), Tone::Muted),
    }
}

fn acme_editor(state: State) -> View {
    let accounts = state.acme_accounts;
    let dns_accounts = state.dns_accounts;
    let orders = state.acme_orders;
    let selected_account = state.acme_account_id;
    let selected_dns = state.dns_account_id;
    let challenge = state.challenge;
    let busy = state.busy;
    let disabled = move || state.acme_disabled();
    let list_pending =
        move || state.acme_loading.get() || state.acme_load_error.with(Option::is_some);
    let create_account_state = state;
    let delete_account_state = state;
    let create_dns_state = state;
    let delete_dns_state = state;
    let provider_state = state;

    let account_list = dynamic(move || {
        let list = accounts.get();
        if list.is_empty() {
            if list_pending() {
                return view();
            }
            return empty_state(
                t!("infra3_acme_accounts_empty_title"),
                Some(t!("infra3_acme_accounts_empty_desc")),
                None,
            );
        }
        let mut col = view().w_full().flex_col().gap(px(4.0));
        for account in list.iter() {
            let id = account.id;
            let name = account.name.clone();
            let st = delete_account_state;
            let left = view()
                .flex_1()
                .min_w(px(160.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(pick_chip(
                    account.name.clone(),
                    move || selected_account.get() == Some(id),
                    move || selected_account.set(Some(id)),
                ))
                .child(view().flex_1().min_w(px(0.0)).child(copyable(
                    td_muted(account.directory_url.clone()),
                    t!("certificate.acme_directory"),
                    account.directory_url.clone(),
                )));
            col = col.child(toolbar(
                left,
                button_danger_outline(t!("certificate.delete"), disabled, move || {
                    st.open(Dialog::DeleteAcmeAccount(id, name.clone()))
                }),
            ));
        }
        col
    });
    let dns_list = dynamic(move || {
        let list = dns_accounts.get();
        if list.is_empty() {
            if list_pending() {
                return view();
            }
            return empty_state(
                t!("infra3_acme_dns_empty_title"),
                Some(t!("infra3_acme_dns_empty_desc")),
                None,
            );
        }
        let mut col = view().w_full().flex_col().gap(px(4.0));
        for account in list.iter() {
            let id = account.id;
            let name = account.name.clone();
            let st = delete_dns_state;
            let provider_tone = if account.provider.is_empty() {
                Tone::Muted
            } else {
                Tone::Info
            };
            let left = action_group()
                .child(pick_chip(
                    account.name.clone(),
                    move || selected_dns.get() == Some(id),
                    move || selected_dns.set(Some(id)),
                ))
                .child(status_badge(account.provider.clone(), move || {
                    provider_tone
                }));
            col = col.child(toolbar(
                left,
                button_danger_outline(t!("certificate.delete"), disabled, move || {
                    st.open(Dialog::DeleteDnsAccount(id, name.clone()))
                }),
            ));
        }
        col
    });
    let order_list = dynamic(move || {
        let list = orders.get();
        if list.is_empty() {
            if list_pending() {
                return view();
            }
            return empty_state(
                t!("infra3_acme_orders_empty_title"),
                Some(t!("infra3_acme_orders_empty_desc")),
                None,
            );
        }
        let mut col = view().w_full().flex_col().gap(px(4.0));
        for order in list.iter() {
            let (status_label, status_tone) = acme_order_status(&order.status);
            let order_name = format!("#{} {}", order.id, order.name);
            let detail = format!("{} · {}", order.challenge, order.detail);
            col = col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(status_badge(status_label, move || status_tone))
                    .child(status_badge(order.challenge.clone(), || Tone::Info))
                    .child(copyable(
                        td(order_name),
                        t!("infra5_id"),
                        order.id.to_string(),
                    ))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(120.0))
                            .child(with_tip(td_muted(detail.clone()), detail)),
                    ),
            );
        }
        col
    });

    let challenge_chips = chip_group()
        .child(pick_chip(
            "HTTP-01".into(),
            move || challenge.with(|v| v == "http-01"),
            move || challenge.set("http-01".into()),
        ))
        .child(pick_chip(
            "DNS-01".into(),
            move || challenge.with(|v| v == "dns-01"),
            move || challenge.set("dns-01".into()),
        ));
    let provider_chips = chip_group()
        .child(pick_chip(
            "cloudflare".into(),
            move || provider_state.dns_provider.with(|v| v == "cloudflare"),
            move || provider_state.dns_provider.set("cloudflare".into()),
        ))
        .child(pick_chip(
            "webhook".into(),
            move || provider_state.dns_provider.with(|v| v == "webhook"),
            move || provider_state.dns_provider.set("webhook".into()),
        ));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(inline_alert(t!("certificate.acme_hint"), || Tone::Warning))
        .child(dynamic(move || {
            if state.acme_loading.get() {
                loading_state(t!("infra5_cert_acme_loading"))
            } else if let Some(error) = state.acme_load_error.get() {
                view()
                    .flex_col()
                    .items_start()
                    .gap(px(6.0))
                    .child(error_state(error))
                    .child(button_secondary_state(
                        t!("common.refresh"),
                        disabled,
                        move || state.load_acme(),
                    ))
            } else {
                view()
            }
        }))
        .child(
            text(t!("certificate.acme_accounts_title"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(account_list)
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("certificate.acme_account_name"),
                    text_field("letsencrypt".into(), state.acme_account_name, move |v| {
                        state.acme_account_name.set(v)
                    })
                    .readonly(move || busy.get())
                    .on_submit(move |_: &str| state.create_acme_account()),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("certificate.acme_account_email"),
                    text_field(
                        "ops@example.com".into(),
                        state.acme_account_email,
                        move |v| state.acme_account_email.set(v),
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("certificate.acme_directory"),
                    text_field(
                        "https://acme-v02.api.letsencrypt.org/directory".into(),
                        state.acme_account_dir,
                        move |v| state.acme_account_dir.set(v),
                    ),
                    None,
                )))
                .child(form_cell(button_secondary_state(
                    move || {
                        if busy.get() {
                            nsh_core::t!("common.saving")
                        } else {
                            nsh_core::t!("certificate.acme_add_account")
                        }
                    },
                    disabled,
                    move || create_account_state.create_acme_account(),
                ))),
        )
        .child(
            text(t!("certificate.acme_dns_title"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(dns_list)
        .child(
            form_grid()
                .child(form_cell(field_group(
                    t!("certificate.acme_dns_name"),
                    text_field("cloudflare".into(), state.dns_name, move |v| {
                        state.dns_name.set(v)
                    })
                    .readonly(move || busy.get())
                    .on_submit(move |_: &str| state.create_dns_account()),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("certificate.acme_dns_provider"),
                    provider_chips,
                    None,
                )))
                .child(form_cell(field_group(
                    t!("certificate.acme_dns_credentials"),
                    password_field(
                        r#"{"api_token":"..."}"#.into(),
                        state.dns_credentials,
                        move |v| state.dns_credentials.set(v),
                    ),
                    None,
                )))
                .child(form_cell(button_secondary_state(
                    move || {
                        if busy.get() {
                            nsh_core::t!("common.saving")
                        } else {
                            nsh_core::t!("certificate.acme_add_dns")
                        }
                    },
                    disabled,
                    move || create_dns_state.create_dns_account(),
                ))),
        )
        .child(
            text(t!("certificate.acme_issue_title"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(field_group(
            t!("certificate.name"),
            text_field(t!("certificate.name_hint"), state.name, move |v| {
                state.name.set(v)
            }),
            None,
        ))
        .child(field_group(
            t!("certificate.primary"),
            text_field(t!("certificate.primary_hint"), state.primary, move |v| {
                state.primary.set(v)
            }),
            None,
        ))
        .child(field_group(
            t!("certificate.san"),
            text_field(t!("certificate.san_hint"), state.san, move |v| {
                state.san.set(v)
            }),
            Some(t!("certificate.acme_san_hint")),
        ))
        .child(field_group(
            t!("certificate.acme_challenge"),
            challenge_chips,
            Some(t!("certificate.acme_challenge_hint")),
        ))
        .child(
            text(t!("certificate.acme_orders_title"))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(order_list)
}

fn modal(state: State, dialog: Dialog) -> impl IntoElement {
    let title = dialog.title();
    let badge = match &dialog {
        Dialog::Issue | Dialog::Upload | Dialog::Acme => {
            Some((t!("dlginfra_badge_create"), Tone::Info))
        }
        Dialog::Renew(_) => Some((t!("dlginfra_badge_warning"), Tone::Warning)),
        Dialog::Delete(_) | Dialog::DeleteAcmeAccount(..) | Dialog::DeleteDnsAccount(..) => {
            Some((t!("dlginfra_badge_delete"), Tone::Danger))
        }
        _ => None,
    };
    let account_deletion = dialog.account_deletion();
    let close: Rc<dyn Fn()> = Rc::new(move || {
        if account_deletion {
            if !state.busy.get_untracked() {
                state.dialog.set(Some(Dialog::Acme));
            }
        } else {
            state.close();
        }
    });
    let cancel = close.clone();
    let content = match &dialog {
        Dialog::Issue => editor(state, false),
        Dialog::Upload => editor(state, true),
        Dialog::Acme => acme_editor(state),
        Dialog::Details(c) => details(state, c),
        Dialog::Bind(c) => bind_form(state, c),
        Dialog::Auto(c) => inline_alert(
            t!(
                "certificate.auto_desc",
                name = c.name.clone(),
                action = title.clone()
            ),
            || Tone::Warning,
        ),
        Dialog::Renew(c) => {
            inline_alert(t!("certificate.renew_desc", name = c.name.clone()), || {
                Tone::Warning
            })
        }
        Dialog::Delete(c) => {
            inline_alert(t!("certificate.delete_desc", name = c.name.clone()), || {
                Tone::Danger
            })
        }
        Dialog::DeleteAcmeAccount(_, name) => inline_alert(
            t!("certificate.acme_delete_account_desc", name = name.clone()),
            || Tone::Danger,
        ),
        Dialog::DeleteDnsAccount(_, name) => inline_alert(
            t!("certificate.acme_delete_dns_desc", name = name.clone()),
            || Tone::Danger,
        ),
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(content);
    let mut frame = ModalFrame::new(title, 600.0, close, body);
    if let Some((label, tone)) = badge {
        frame = frame.badge(label, tone);
    }
    if !matches!(dialog, Dialog::Details(_)) {
        let binding = matches!(dialog, Dialog::Bind(_));
        let acme = matches!(dialog, Dialog::Acme);
        let dangerous = binding
            || account_deletion
            || matches!(
                dialog,
                Dialog::Delete(_) | Dialog::Upload | Dialog::Renew(_)
            )
            || matches!(&dialog, Dialog::Auto(c) if c.auto_renew);
        let footer = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(8.0))
            .child(dynamic(move || {
                if acme {
                    if let Some(error) = state.acme_error.get() {
                        Some(error_state(error))
                    } else {
                        state
                            .acme_notice
                            .get()
                            .map(|message| inline_alert(message, || Tone::Success))
                    }
                } else {
                    state.form_error.get().map(error_state)
                }
            }));
        let actions = action_group()
            .w_full()
            .justify_end()
            .child(button_secondary_state(
                t!("common.cancel"),
                move || state.busy.get(),
                move || cancel(),
            ));
        if acme {
            return modal_frame(
                frame.footer(footer.child(actions.child(button_primary_state(
                    move || {
                        if state.busy.get() {
                            t!("certificate.busy")
                        } else {
                            t!("certificate.acme_issue")
                        }
                    },
                    move || state.acme_disabled(),
                    move || state.submit_acme(),
                )))),
            );
        }
        let label = move || {
            if state.busy.get() {
                t!("certificate.busy")
            } else {
                t!("certificate.confirm")
            }
        };
        let submit = move || state.submit(dialog.clone());
        let disabled = move || state.busy.get() || (binding && state.site_id.get().is_none());
        frame = frame.footer(footer.child(if dangerous {
            actions.child(danger_confirm(label, disabled, submit))
        } else {
            actions.child(button_primary_state(label, disabled, submit))
        }));
    }
    modal_frame(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acme_payload_requires_account_and_dns_account() {
        crate::with_page_owner(|| {
            let state = State::new();
            state.name.set("demo".into());
            state.primary.set("demo.example.com".into());
            assert!(state.acme_body().is_err());
            state.acme_account_id.set(Some(1));
            let body = state.acme_body().unwrap();
            assert_eq!(body["account_id"], 1);
            assert_eq!(body["challenge"], "http-01");
            assert_eq!(body["domains"], json!(["demo.example.com"]));
            state.challenge.set("dns-01".into());
            assert!(state.acme_body().is_err());
            state.dns_account_id.set(Some(2));
            let body = state.acme_body().unwrap();
            assert_eq!(body["dns_account_id"], 2);
            state.name.set("x".into());
            assert!(state.acme_body().is_err());
        });
    }

    #[component]
    fn AcmeAccountsSurface() -> impl IntoElement {
        let mut state = State::new();
        state.manage = true;
        state.acme_accounts.set(vec![Rc::new(AcmeAccount {
            id: 3,
            name: "le-prod".into(),
            directory_url: "https://acme-v02.example/directory".into(),
            email: "ops@example.com".into(),
            account_url: "https://acme-v02.example/acct/3".into(),
        })]);
        state.dns_accounts.set(vec![Rc::new(DnsAccount {
            id: 5,
            name: "cf-prod".into(),
            provider: "cloudflare".into(),
            has_credentials: true,
        })]);
        state.dialog.set(Some(Dialog::Acme));
        page_view(state)
    }

    #[test]
    fn deleting_acme_and_dns_accounts_requires_confirmation() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<AcmeAccountsSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items.iter().any(
                |item| matches!(item, MountItem::Text { text, .. } if text.text.ends_with(key)),
            )
        };
        assert!(has(&mounted, "certificate.delete"));
        let mut node = mounted
            .iter()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.ends_with("certificate.delete") => {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        while !core.listens(node, EventKind::Press) {
            node = mounted
                .iter()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .unwrap();
        }
        core.component_event(node, EventKind::Press, &EventPayload::None);
        let changed = core.commit().unwrap().items;
        assert!(
            (has(&changed, "certificate.acme_delete_account_title")
                && has(&changed, "certificate.acme_delete_account_desc"))
                || (has(&changed, "certificate.acme_delete_dns_title")
                    && has(&changed, "certificate.acme_delete_dns_desc")),
            "account delete must open a confirmation dialog"
        );
        crate::with_page_owner(|| {
            assert_eq!(
                Dialog::DeleteAcmeAccount(3, "le-prod".into()).title(),
                nsh_core::t!("certificate.acme_delete_account_title").to_string()
            );
            assert_eq!(
                Dialog::DeleteDnsAccount(5, "cf-prod".into()).title(),
                nsh_core::t!("certificate.acme_delete_dns_title").to_string()
            );
        });
    }

    #[test]
    fn primary_precedes_sans_and_duplicates_are_removed() {
        crate::with_page_owner(|| {
            let names = parse_domains(
                " Demo.EXAMPLE.com ",
                "www.example.com, demo.example.com; *.other.test",
            )
            .unwrap();
            assert_eq!(
                names,
                ["demo.example.com", "www.example.com", "*.other.test"]
            );
            assert!(parse_domains("", "example.com").is_err());
            let many = (0..20)
                .map(|n| format!("a{n}.test"))
                .collect::<Vec<_>>()
                .join(",");
            assert!(parse_domains("demo.test", &many).is_err());
        });
    }

    #[component]
    fn CertificateSurface() -> impl IntoElement {
        let mut state = State::new();
        state.manage = true;
        state.openssl.set(Some("OpenSSL 3".into()));
        state.sites.set(vec![
            WebsiteItem {
                id: 7,
                name: "bound".into(),
                enabled: true,
                ..Default::default()
            },
            WebsiteItem {
                id: 8,
                name: "new-site".into(),
                enabled: true,
                domains: vec!["app.example.com".into()],
                ..Default::default()
            },
        ]);
        state.items.set(vec![Rc::new(serde_json::from_value(json!({
            "id":9, "name":"demo", "path":"/certs/demo/cert.pem",
            "primary_domain":"app.example.com", "san_domains":["www.example.com"],
            "subject":"app.example.com","issuer":"Zaook Local Root CA","source":"selfsigned",
            "key_type":"EC256","managed":true,"discovered":false,"has_key":true,"auto_renew":false,
            "valid_from":1767225600,"valid_to":1775001600,"days_left":10,"status":"expiring",
            "created_at":1767225600,"website_ids":[7]
        })).unwrap())]);
        page_view(state)
    }

    #[test]
    fn inventory_and_dialogs_at_desktop_and_mobile_widths() {
        use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};
        for width in [1280.0, 390.0] {
            let size = Size::new(Points(width), Points(800.0));
            for (action, expected) in [
                ("certificate.upload", "certificate.key_pem"),
                ("certificate.issue", "EC384"),
                ("certificate.acme_issue", "certificate.acme_title"),
                ("certificate.details", "certificate.ca_hint"),
                ("certificate.bind", "new-site"),
                ("certificate.renew", "certificate.renew_desc"),
                ("certificate.auto_enable", "certificate.auto_desc"),
            ] {
                let mut core = Core::new(ApproxTextEngine, size);
                core.set_environment(Environment {
                    os: Os::Web,
                    window: size,
                    ..Default::default()
                });
                core.mount_root(&Root::new::<CertificateSurface>(|| ()));
                let mounted = core.commit().unwrap().items;
                let has = |items: &[MountItem], key: &str| {
                    items.iter().any(
                    |item| matches!(item,MountItem::Text { text,.. } if text.text.ends_with(key))
                )
                };
                for label in [
                    "app.example.com",
                    "www.example.com",
                    "Zaook Local Root CA",
                    "bound",
                    "certificate.reminder",
                    "certificate.auto_off",
                ] {
                    assert!(has(&mounted, label), "missing {label} at {width}");
                }
                let mut node = mounted
                    .iter()
                    .find_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.ends_with(action) => {
                            Some(*id)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {action} at {width}"));
                while !core.listens(node, EventKind::Press) {
                    node = mounted
                        .iter()
                        .find_map(|item| match item {
                            MountItem::Insert { parent, child, .. } if *child == node => {
                                Some(*parent)
                            }
                            _ => None,
                        })
                        .unwrap();
                }
                core.component_event(node, EventKind::Press, &EventPayload::None);
                let changes = core.commit().unwrap().items;
                assert!(
                    has(&changes, expected),
                    "missing {expected} after {action} at {width}"
                );
                if action == "certificate.auto_enable" {
                    let dialog = changes
                        .iter()
                        .find_map(|item| match item {
                            MountItem::Events { id, events }
                                if events.contains(EventKind::RequestClose) =>
                            {
                                Some(*id)
                            }
                            _ => None,
                        })
                        .expect("renewal confirmation accepts Escape");
                    core.component_event(dialog, EventKind::RequestClose, &EventPayload::None);
                    let dismissed = core.commit().unwrap().items;
                    assert!(dismissed.iter().any(|item| {
                        matches!(item, MountItem::Remove { id } | MountItem::Delete { id } if *id == dialog)
                    }));
                }
            }
        }
    }
}
