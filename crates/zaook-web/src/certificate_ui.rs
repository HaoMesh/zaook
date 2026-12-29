//! 证书管理页：扫描本机 TLS 证书、到期提醒、签发与删除自签证书。
//!
//! 布局遵循 `docs/ui-spec.md`：`page_shell` + `toolbar` + `table_panel` + `modal_frame`。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::ui::{
    ModalFrame, Tone, button_danger, button_primary_state, button_secondary,
    button_secondary_state, field_group, inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    action_group, empty_state, error_state, form_cell, form_grid, loading_state, page_shell,
    table_head, table_panel, table_row, td, td_muted, th, toolbar,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CertItem {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub issuer: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub not_before: i64,
    #[serde(default)]
    pub not_after: i64,
    #[serde(default)]
    pub days_left: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub managed: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct OpenSslInfo {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub version: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CertListData {
    #[serde(default)]
    pub openssl: OpenSslInfo,
    #[serde(default)]
    pub issue_dir: String,
    #[serde(default)]
    pub items: Vec<CertItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeleteTarget {
    pub name: String,
}

#[derive(Clone, PartialEq)]
pub struct IssueEditor {
    pub name: Signal<String>,
    pub domains: Signal<String>,
    pub days: Signal<String>,
    pub busy: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
}

impl IssueEditor {
    fn new() -> Self {
        Self {
            name: signal(String::new()),
            domains: signal(String::new()),
            days: signal("365".to_string()),
            busy: signal(false),
            error: signal(None),
        }
    }
}

#[derive(Clone, Copy)]
pub struct CertState {
    pub items: Signal<Vec<CertItem>>,
    pub openssl: Signal<OpenSslInfo>,
    pub issue_dir: Signal<String>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub notice: Signal<Option<SharedString>>,
    pub loaded: Signal<bool>,
    pub editor: Signal<Option<IssueEditor>>,
    pub confirm: Signal<Option<Rc<DeleteTarget>>>,
    pub deleting: Signal<bool>,
}

impl CertState {
    pub fn new() -> Self {
        Self {
            items: signal(Vec::new()),
            openssl: signal(OpenSslInfo::default()),
            issue_dir: signal(String::new()),
            loading: signal(false),
            error: signal(None),
            notice: signal(None),
            loaded: signal(false),
            editor: signal(None),
            confirm: signal(None),
            deleting: signal(false),
        }
    }

    pub fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<CertListData>("/api/v1/certificates").await {
                Ok(data) => {
                    self.openssl.set(data.openssl);
                    self.issue_dir.set(data.issue_dir);
                    self.items.set(data.items);
                    self.loaded.set(true);
                }
                Err(e) => self.error.set(Some(SharedString::from(e))),
            }
            self.loading.set(false);
        });
    }

    fn open_create(self) {
        self.notice.set(None);
        self.editor.set(Some(IssueEditor::new()));
    }

    fn ask_delete(self, item: CertItem) {
        self.confirm
            .set(Some(Rc::new(DeleteTarget { name: item.name })));
    }

    fn confirm_delete(self, target: Rc<DeleteTarget>) {
        if self.deleting.get_untracked() {
            return;
        }
        self.deleting.set(true);
        self.confirm.set(None);
        let name = target.name.clone();
        spawn(async move {
            let path = format!("/api/v1/certificates/{name}");
            let res = crate::api_delete_ok_authed(&path).await;
            self.deleting.set(false);
            match res {
                Ok(()) => {
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "certificate.deleted_toast"
                    ))));
                    self.load();
                }
                Err(e) => self.error.set(Some(SharedString::from(e))),
            }
        });
    }

    fn submit(self, ed: IssueEditor) {
        if ed.busy.get_untracked() {
            return;
        }
        let name = ed.name.get_untracked().trim().to_ascii_lowercase();
        let name_ok = (2..=32).contains(&name.len())
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !name_ok {
            ed.error.set(Some(SharedString::from(nsh_core::t!(
                "certificate.err_name"
            ))));
            return;
        }
        let domains: Vec<String> = ed
            .domains
            .get_untracked()
            .split(|c: char| c == ',' || c == ';' || c == '\n' || c.is_whitespace())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if domains.is_empty() {
            ed.error.set(Some(SharedString::from(nsh_core::t!(
                "certificate.err_domains"
            ))));
            return;
        }
        let days_raw = ed.days.get_untracked().trim().to_string();
        let days: u32 = match days_raw.parse::<u32>() {
            Ok(d) if (1..=3650).contains(&d) => d,
            _ => {
                ed.error.set(Some(SharedString::from(nsh_core::t!(
                    "certificate.err_days"
                ))));
                return;
            }
        };
        ed.busy.set(true);
        ed.error.set(None);
        let body = json!({ "name": name, "domains": domains, "days": days });
        let ed_done = ed.clone();
        spawn(async move {
            let res: Result<CertItem, String> =
                crate::api_post_authed::<CertItem>("/api/v1/certificates/self-signed", &body).await;
            ed_done.busy.set(false);
            match res {
                Ok(_) => {
                    self.editor.set(None);
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "certificate.issued_toast"
                    ))));
                    self.load();
                }
                Err(e) => ed_done.error.set(Some(SharedString::from(e))),
            }
        });
    }
}

impl Default for CertState {
    fn default() -> Self {
        Self::new()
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

fn days_text(days_left: i64) -> SharedString {
    if days_left < 0 {
        SharedString::from(nsh_core::t!("certificate.expired_ago", days = -days_left))
    } else {
        SharedString::from(nsh_core::t!("certificate.days_left", days = days_left))
    }
}

pub fn certificate_page() -> impl IntoElement {
    let state = CertState::new();
    state.load();
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.editor.get().map(|ed| editor_modal(state, ed))
        }))
        .child(dynamic(move || {
            state
                .confirm
                .get()
                .map(|target| delete_modal(state, target))
        }))
}

fn body_view(state: CertState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let notice = state.notice;
    let loaded = state.loaded;

    let status_strip = dynamic(move || {
        let info = state.openssl.get();
        if info.available {
            let version = info.version.clone();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(status_badge(SharedString::from(version), || Tone::Success))
        } else {
            inline_alert(
                SharedString::from(nsh_core::t!("certificate.openssl_missing")),
                || Tone::Warning,
            )
        }
    });

    let header = table_head()
        .child(
            view()
                .w(px(180.0))
                .flex_none()
                .child(th(nsh_core::t!("certificate.col_name"))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(180.0))
                .child(th(nsh_core::t!("certificate.col_domains"))),
        )
        .child(
            view()
                .w(px(150.0))
                .flex_none()
                .child(th(nsh_core::t!("certificate.col_issuer"))),
        )
        .child(
            view()
                .w(px(110.0))
                .flex_none()
                .child(th(nsh_core::t!("certificate.col_expires"))),
        )
        .child(
            view()
                .w(px(130.0))
                .flex_none()
                .child(th(nsh_core::t!("certificate.col_status"))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(th(nsh_core::t!("certificate.col_actions"))),
        );

    let table = table_panel().child(header).child(dynamic(move || {
        let list = items.get();
        if list.is_empty() {
            if loading.get() {
                return loading_state(nsh_core::t!("certificate.loading"));
            }
            if loaded.get() {
                return empty_state(
                    nsh_core::t!("certificate.empty_title"),
                    Some(nsh_core::t!("certificate.empty_desc").to_string()),
                    None,
                );
            }
            return view();
        }
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .children(list.into_iter().map(|item| cert_row(state, item)))
    }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(toolbar(
            status_strip,
            action_group()
                .child(button_secondary_state(
                    nsh_core::t!("common.refresh"),
                    move || loading.get(),
                    move || state.load(),
                ))
                .child(button_secondary(
                    nsh_core::t!("certificate.issue"),
                    move || state.open_create(),
                )),
        ))
        .child(when(
            move || error.get().is_some(),
            move || error_state(move || error.get().map(|e| e.to_string()).unwrap_or_default()),
        ))
        .child(when(
            move || notice.get().is_some(),
            move || {
                inline_alert(
                    move || notice.get().map(|n| n.to_string()).unwrap_or_default(),
                    || Tone::Success,
                )
            },
        ))
        .child(table)
}

fn cert_row(state: CertState, item: CertItem) -> View {
    let tone_code: u8 = match item.status.as_str() {
        "ok" => 0,
        "expiring" => 1,
        "expired" => 2,
        _ => 3,
    };
    let days = item.days_left;
    let delete_item = item.clone();
    let managed = item.managed;
    let domains = if item.domains.is_empty() {
        "—".to_string()
    } else {
        item.domains.join(", ")
    };
    let name_col = view()
        .w(px(180.0))
        .flex_none()
        .flex_col()
        .gap(px(2.0))
        .child(td(item.name.clone()))
        .child(td_muted(item.path.clone()));
    let status_tone = move || match tone_code {
        0 => Tone::Success,
        1 => Tone::Warning,
        2 => Tone::Danger,
        _ => Tone::Muted,
    };
    table_row()
        .child(name_col)
        .child(view().flex_1().min_w(px(180.0)).child(td(domains)))
        .child(
            view()
                .w(px(150.0))
                .flex_none()
                .child(td_muted(item.issuer.clone())),
        )
        .child(
            view()
                .w(px(110.0))
                .flex_none()
                .child(td(SharedString::from(fmt_date(item.not_after)))),
        )
        .child(
            view()
                .w(px(130.0))
                .flex_none()
                .child(status_badge(days_text(days), status_tone)),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(when(
                    move || managed,
                    move || {
                        let item = delete_item.clone();
                        button_danger(nsh_core::t!("certificate.btn_delete"), move || {
                            state.ask_delete(item.clone())
                        })
                    },
                )),
        )
}

fn editor_modal(state: CertState, ed: IssueEditor) -> impl IntoElement {
    let closing = state;
    let ed_close = ed.clone();
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !ed_close.busy.get_untracked() {
            closing.editor.set(None);
        }
    });
    let cancel_btn = on_close.clone();
    let ed_body = ed.clone();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("certificate.field_name"),
                    text_field(
                        nsh_core::t!("certificate.field_name_placeholder"),
                        ed_body.name,
                        {
                            let name = ed_body.name;
                            move |v| name.set(v)
                        },
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("certificate.field_days"),
                    text_field("365".to_string(), ed_body.days, {
                        let days = ed_body.days;
                        move |v| days.set(v)
                    }),
                    Some(nsh_core::t!("certificate.field_days_hint")),
                ))),
        )
        .child(field_group(
            nsh_core::t!("certificate.field_domains"),
            text_field(
                nsh_core::t!("certificate.field_domains_placeholder"),
                ed_body.domains,
                {
                    let domains = ed_body.domains;
                    move |v| domains.set(v)
                },
            ),
            Some(nsh_core::t!("certificate.field_domains_hint")),
        ))
        .child(when(
            {
                let err = ed_body.error;
                move || err.get().is_some()
            },
            {
                let err = ed_body.error;
                move || {
                    inline_alert(
                        move || err.get().map(|e| e.to_string()).unwrap_or_default(),
                        || Tone::Danger,
                    )
                }
            },
        ));
    let busy = ed.busy;
    let save_ed = ed;
    let footer = view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            move || busy.get(),
            move || cancel_btn(),
        ))
        .child(button_primary_state(
            move || {
                if busy.get() {
                    nsh_core::t!("certificate.issuing")
                } else {
                    nsh_core::t!("certificate.btn_issue")
                }
            },
            move || busy.get(),
            move || state.submit(save_ed.clone()),
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("certificate.editor_title"),
            600.0,
            on_close,
            body,
        )
        .subtitle(SharedString::from(nsh_core::t!(
            "certificate.editor_subtitle"
        )))
        .footer(footer),
    )
}

fn delete_modal(state: CertState, target: Rc<DeleteTarget>) -> impl IntoElement {
    let closing = state;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !closing.deleting.get_untracked() {
            closing.confirm.set(None);
        }
    });
    let cancel_btn = on_close.clone();
    let target_for_confirm = target.clone();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            text(SharedString::from(nsh_core::t!(
                "certificate.delete_desc",
                name = target.name.clone()
            )))
            .text_size(px(13.0))
            .text_color(move || theme().foreground),
        );
    let footer = view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            || false,
            move || cancel_btn(),
        ))
        .child(button_danger(
            nsh_core::t!("certificate.btn_confirm_delete"),
            move || state.confirm_delete(target_for_confirm.clone()),
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("certificate.delete_title"),
            440.0,
            on_close,
            body,
        )
        .footer(footer),
    )
}
