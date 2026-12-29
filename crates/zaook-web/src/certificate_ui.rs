//! 证书库存、到期提醒、签发和部署，共用网站模块的站点数据。
use std::rc::Rc;

use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ui::{
        ModalFrame, Tone, button_danger, button_danger_outline, button_primary_state,
        button_secondary, button_secondary_state, field_group, filter_chip, inline_alert, kv_row,
        modal_frame, password_field, status_badge, text_field,
    },
    ui_layout::{
        action_group, chip_group, empty_state, error_state, form_cell, form_grid, loading_state,
        page_shell, table_head, table_panel, table_row, td, td_muted, th, toolbar,
    },
    website_ui::{WebsiteItem, WebsiteListData},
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
    fn source_label(&self) -> String {
        match self.source.as_str() {
            "acme" => t!("certificate.acme"),
            "selfsigned" => t!("certificate.selfsigned"),
            _ if self.discovered => t!("certificate.local"),
            _ => t!("certificate.manual"),
        }
    }
    fn renewable(&self) -> bool {
        self.managed || self.source == "acme"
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
            _ => (t!("certificate.valid"), Tone::Success),
        };
        let caption = if self.status == "expired" {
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
    Details(Rc<CertItem>),
    Bind(Rc<CertItem>),
    Renew(Rc<CertItem>),
    Auto(Rc<CertItem>),
    Delete(Rc<CertItem>),
}

impl Dialog {
    fn title(&self) -> String {
        match self {
            Self::Issue => t!("certificate.issue"),
            Self::Upload => t!("certificate.upload"),
            Self::Details(_) => t!("certificate.details"),
            Self::Bind(_) => t!("certificate.bind"),
            Self::Renew(_) => t!("certificate.renew"),
            Self::Auto(c) if c.auto_renew => t!("certificate.auto_disable"),
            Self::Auto(_) => t!("certificate.auto_enable"),
            Self::Delete(_) => t!("certificate.delete_title"),
        }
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
    notice: Signal<bool>,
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
        Self {
            manage: matches!(role.as_deref(), Some("admin" | "operator")),
            items: signal(Vec::new()),
            sites: signal(Vec::new()),
            site_error: signal(None),
            openssl: signal(None),
            ca_path: signal(String::new()),
            loading: signal(false),
            error: signal(None),
            notice: signal(false),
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
        }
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
        self.notice.set(false);
        self.form_error.set(None);
        self.name.set(String::new());
        self.primary.set(String::new());
        self.san.set(String::new());
        self.days.set("365".into());
        self.algorithm.set("RSA2048".into());
        self.site_id.set(None);
        self.dialog.set(Some(dialog));
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            self.key.set(String::new());
            self.cert.set(String::new());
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
            self.key.set(String::new());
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
            Dialog::Details(_) => unreachable!("read-only dialog"),
        }
    }

    fn submit(self, dialog: Dialog) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.form_error.set(None);
        spawn(async move {
            let result = self.send(dialog).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.close();
                    self.notice.set(true);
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
    let mut actions = action_group().child(button_secondary_state(
        t!("common.refresh"),
        move || state.loading.get(),
        move || {
            state.notice.set(false);
            state.load();
        },
    ));
    if state.manage {
        actions = actions
            .child(button_secondary(t!("certificate.upload"), move || {
                state.open(Dialog::Upload)
            }))
            .child(button_primary_state(
                t!("certificate.issue"),
                move || state.loading.get(),
                move || state.open(Dialog::Issue),
            ));
    }
    let summary = dynamic(move || {
        let mut row = action_group().child(td(t!(
            "certificate.count",
            count = state.items.with(Vec::len)
        )));
        if let Some(version) = state.openssl.get() {
            row = row.child(status_badge(
                version
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" "),
                || Tone::Success,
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
        .child(when(
            move || state.notice.get(),
            move || inline_alert(t!("certificate.updated"), || Tone::Success),
        ))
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
        .child(dynamic(move || table(state)));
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

fn column() -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(4.0))
}

fn table(state: State) -> View {
    if state.loading.get() {
        return loading_state(t!("certificate.loading"));
    }
    let narrow = window().width.0 < 1000.0;
    state.items.with(|items| {
        if items.is_empty() {
            if state.error.get().is_some() {
                return view();
            }
            return table_panel().child(empty_state(
                t!("certificate.empty_title"),
                Some(t!("certificate.empty_desc")),
                None,
            ));
        }
        let mut panel = table_panel();
        if !narrow {
            panel = panel.child(
                table_head().children(
                    [
                        t!("certificate.col_domains"),
                        t!("certificate.col_issuer"),
                        t!("certificate.col_validity"),
                        t!("certificate.col_sites"),
                    ]
                    .into_iter()
                    .map(|title| column().child(th(title))),
                ),
            );
        }
        panel.children(items.iter().map(|item| cert_row(state, item, narrow)))
    })
}

fn cert_row(state: State, item: &Rc<CertItem>, narrow: bool) -> View {
    let field = |label: String| {
        if narrow {
            view()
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
    let data = view()
        .w_full()
        .min_w(px(0.0))
        .when(narrow, |v| v.flex_col())
        .when(!narrow, |v| v.flex_row())
        .gap(px(12.0))
        .child(
            field(t!("certificate.col_domains"))
                .child(td(item.primary_domain.clone()))
                .child(td_muted(item.san())),
        )
        .child(
            field(t!("certificate.col_issuer"))
                .child(td(format!("{} · {}", item.source_label(), item.key_type)))
                .child(td_muted(item.issuer.clone())),
        )
        .child(
            field(t!("certificate.col_validity"))
                .child(td(item.validity()))
                .child(item.badge()),
        )
        .child(
            field(t!("certificate.col_sites"))
                .child(td(state.site_names(item)))
                .child(td_muted(item.name.clone())),
        );
    let details = item.clone();
    let mut actions = action_group()
        .child(button_secondary(t!("certificate.details"), move || {
            state.open(Dialog::Details(details.clone()))
        }));
    let mut auto = action_group();
    if state.manage && item.renewable() {
        let c = item.clone();
        let enabled = c.auto_renew;
        auto = auto.child(filter_chip(
            item.auto_label(),
            move || enabled,
            move || state.open(Dialog::Auto(c.clone())),
        ));
        let c = item.clone();
        actions = actions.child(button_secondary(t!("certificate.renew"), move || {
            state.open(Dialog::Renew(c.clone()))
        }));
    } else {
        auto = auto.child(td_muted(item.auto_label()));
    }
    if state.manage {
        let c = item.clone();
        let disabled = !item.has_key || item.status == "expired";
        actions = actions.child(button_secondary_state(
            t!("certificate.bind"),
            move || disabled,
            move || state.open(Dialog::Bind(c.clone())),
        ));
        if item.managed {
            let c = item.clone();
            let bound = !c.website_ids.is_empty();
            actions = actions.child(button_danger_outline(
                t!("certificate.delete"),
                move || bound,
                move || state.open(Dialog::Delete(c.clone())),
            ));
        }
    }
    table_row()
        .flex_col()
        .items_start()
        .child(data)
        .child(toolbar(auto, actions))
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
                filter_chip(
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

fn details(state: State, c: &CertItem) -> View {
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(toolbar(td(c.name.clone()), c.badge()))
        .child(kv_row(t!("certificate.primary"), c.primary_domain.clone()))
        .child(field_group(
            t!("certificate.san"),
            text(c.san())
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
            None,
        ))
        .child(kv_row(t!("certificate.subject"), c.subject.clone()))
        .child(kv_row(t!("certificate.issuer"), c.issuer.clone()))
        .child(kv_row(t!("certificate.source"), c.source_label()))
        .child(kv_row(t!("certificate.algorithm"), c.key_type.clone()))
        .child(kv_row(t!("certificate.col_validity"), c.validity()))
        .child(kv_row(t!("certificate.created"), fmt_date(c.created_at)))
        .child(kv_row(t!("certificate.col_sites"), state.site_names(c)))
        .child(kv_row(t!("certificate.auto"), c.auto_label()))
        .child(kv_row(t!("certificate.path"), c.path.clone()));
    if c.managed {
        body = body
            .child(kv_row(t!("certificate.root"), state.ca_path.get()))
            .child(td_muted(t!("certificate.ca_hint")));
        if !c.website_ids.is_empty() {
            body = body.child(td_muted(t!("certificate.in_use")));
        }
    }
    if !c.has_key {
        body = body.child(inline_alert(t!("certificate.no_key"), || Tone::Warning));
    }
    body
}

fn bind_form(state: State, c: &CertItem) -> View {
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(kv_row(t!("certificate.primary"), c.primary_domain.clone()))
        .child(kv_row(t!("certificate.san"), c.san()))
        .child(inline_alert(t!("certificate.bind_hint"), || Tone::Warning));
    if let Some(error) = state.site_error.get() {
        return body.child(error_state(error));
    }
    body = body.child(th(t!("certificate.bind_target")));
    state.sites.with(|sites| {
        let mut empty = true;
        for site in sites
            .iter()
            .filter(|s| s.enabled && !c.website_ids.contains(&s.id))
        {
            empty = false;
            let id = site.id;
            body = body.child(toolbar(
                filter_chip(
                    site.name.clone(),
                    move || state.site_id.get() == Some(id),
                    move || state.site_id.set(Some(id)),
                ),
                td_muted(site.domains.join(", ")),
            ));
        }
        if empty {
            body = body.child(td_muted(t!("certificate.no_available")));
        }
        body
    })
}

fn modal(state: State, dialog: Dialog) -> impl IntoElement {
    let title = dialog.title();
    let close: Rc<dyn Fn()> = Rc::new(move || state.close());
    let content = match &dialog {
        Dialog::Issue => editor(state, false),
        Dialog::Upload => editor(state, true),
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
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(content)
        .child(dynamic(move || {
            state
                .form_error
                .get()
                .map(|e| inline_alert(e, || Tone::Danger))
        }));
    let mut frame = ModalFrame::new(title, 600.0, close, body);
    if !matches!(dialog, Dialog::Details(_)) {
        let binding = matches!(dialog, Dialog::Bind(_));
        let deleting = matches!(dialog, Dialog::Delete(_));
        let footer = action_group()
            .w_full()
            .justify_end()
            .child(button_secondary_state(
                t!("common.cancel"),
                move || state.busy.get(),
                move || state.close(),
            ));
        let label = move || {
            if state.busy.get() {
                t!("certificate.busy")
            } else {
                t!("certificate.confirm")
            }
        };
        let submit = move || state.submit(dialog.clone());
        frame = frame.footer(if deleting {
            footer.child(button_danger(label, submit))
        } else {
            footer.child(button_primary_state(
                label,
                move || state.busy.get() || (binding && state.site_id.get().is_none()),
                submit,
            ))
        });
    }
    modal_frame(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                ("certificate.details", "certificate.ca_hint"),
                ("certificate.bind", "new-site"),
                ("certificate.renew", "certificate.renew_desc"),
                ("certificate.auto_off", "certificate.auto_desc"),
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
            }
        }
    }
}
