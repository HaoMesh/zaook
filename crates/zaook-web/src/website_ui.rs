//! 网站管理页：Nginx 站点列表、创建 / 编辑、启停与删除。
//!
//! 布局遵循 `docs/ui-spec.md`：`page_shell` + `toolbar` + `table_panel` 系列，
//! 弹窗统一使用 `modal_frame`。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::ui::{
    ModalFrame, Tone, button_danger, button_primary_state, button_secondary,
    button_secondary_state, field_group, filter_chip, inline_alert, modal_frame, status_badge,
    text_field,
};
use crate::ui_layout::{
    action_group, chip_group, empty_state, error_state, form_cell, form_grid, loading_state,
    page_shell, table_head, table_panel, table_row, td, td_muted, th, toolbar,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebsiteItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub ssl_cert: String,
    #[serde(default)]
    pub ssl_key: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NginxInfo {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub running: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebsiteListData {
    #[serde(default)]
    pub nginx: NginxInfo,
    #[serde(default)]
    pub items: Vec<WebsiteItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeleteTarget {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, PartialEq)]
pub struct WebsiteEditor {
    pub id: Option<i64>,
    pub name: Signal<String>,
    pub domains: Signal<String>,
    pub kind: Signal<String>,
    pub root_dir: Signal<String>,
    pub upstream: Signal<String>,
    pub port: Signal<String>,
    pub ssl_cert: Signal<String>,
    pub ssl_key: Signal<String>,
    pub enabled: Signal<bool>,
    pub busy: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
}

impl WebsiteEditor {
    fn new(item: Option<&WebsiteItem>) -> Self {
        let (id, name, domains, kind, root, upstream, port, cert, key, enabled) = match item {
            Some(it) => (
                Some(it.id),
                it.name.clone(),
                it.domains.join(", "),
                it.kind.clone(),
                it.root_dir.clone(),
                it.upstream.clone(),
                it.listen_port.to_string(),
                it.ssl_cert.clone(),
                it.ssl_key.clone(),
                it.enabled,
            ),
            None => (
                None,
                String::new(),
                String::new(),
                "static".to_string(),
                String::new(),
                String::new(),
                "80".to_string(),
                String::new(),
                String::new(),
                true,
            ),
        };
        Self {
            id,
            name: signal(name),
            domains: signal(domains),
            kind: signal(kind),
            root_dir: signal(root),
            upstream: signal(upstream),
            port: signal(port),
            ssl_cert: signal(cert),
            ssl_key: signal(key),
            enabled: signal(enabled),
            busy: signal(false),
            error: signal(None),
        }
    }
}

#[derive(Clone, Copy)]
pub struct WebsiteState {
    pub items: Signal<Vec<WebsiteItem>>,
    pub nginx: Signal<NginxInfo>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub notice: Signal<Option<SharedString>>,
    pub loaded: Signal<bool>,
    pub editor: Signal<Option<WebsiteEditor>>,
    pub confirm: Signal<Option<Rc<DeleteTarget>>>,
    pub busy_id: Signal<i64>,
}

impl WebsiteState {
    pub fn new() -> Self {
        Self {
            items: signal(Vec::new()),
            nginx: signal(NginxInfo::default()),
            loading: signal(false),
            error: signal(None),
            notice: signal(None),
            loaded: signal(false),
            editor: signal(None),
            confirm: signal(None),
            busy_id: signal(0),
        }
    }

    pub fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<WebsiteListData>("/api/v1/websites").await {
                Ok(data) => {
                    self.nginx.set(data.nginx);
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
        self.editor.set(Some(WebsiteEditor::new(None)));
    }

    fn open_edit(self, item: WebsiteItem) {
        self.notice.set(None);
        self.editor.set(Some(WebsiteEditor::new(Some(&item))));
    }

    fn ask_delete(self, item: WebsiteItem) {
        self.confirm.set(Some(Rc::new(DeleteTarget {
            id: item.id,
            name: item.name,
        })));
    }

    fn toggle(self, id: i64, enable: bool) {
        if self.busy_id.get_untracked() != 0 {
            return;
        }
        self.busy_id.set(id);
        self.notice.set(None);
        spawn(async move {
            let path = format!(
                "/api/v1/websites/{id}/{}",
                if enable { "enable" } else { "disable" }
            );
            let res: Result<WebsiteItem, String> =
                crate::api_post_authed::<WebsiteItem>(&path, &json!({})).await;
            self.busy_id.set(0);
            match res {
                Ok(_) => {
                    self.notice.set(Some(SharedString::from(if enable {
                        nsh_core::t!("website.enabled_toast")
                    } else {
                        nsh_core::t!("website.disabled_toast")
                    })));
                    self.load();
                }
                Err(e) => self.error.set(Some(SharedString::from(e))),
            }
        });
    }

    fn confirm_delete(self, target: Rc<DeleteTarget>) {
        if self.busy_id.get_untracked() != 0 {
            return;
        }
        let id = target.id;
        self.busy_id.set(id);
        self.confirm.set(None);
        spawn(async move {
            let path = format!("/api/v1/websites/{id}");
            let res = crate::api_delete_ok_authed(&path).await;
            self.busy_id.set(0);
            match res {
                Ok(()) => {
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "website.deleted_toast"
                    ))));
                    self.load();
                }
                Err(e) => self.error.set(Some(SharedString::from(e))),
            }
        });
    }

    fn submit(self, ed: WebsiteEditor) {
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
            ed.error
                .set(Some(SharedString::from(nsh_core::t!("website.err_name"))));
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
                "website.err_domains"
            ))));
            return;
        }
        let port_raw = ed.port.get_untracked().trim().to_string();
        let port: u16 = if port_raw.is_empty() {
            80
        } else {
            match port_raw.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    ed.error
                        .set(Some(SharedString::from(nsh_core::t!("website.err_port"))));
                    return;
                }
            }
        };
        let kind = ed.kind.get_untracked();
        let root_dir = ed.root_dir.get_untracked().trim().to_string();
        let upstream = ed.upstream.get_untracked().trim().to_string();
        if kind == "static" && !root_dir.starts_with('/') {
            ed.error
                .set(Some(SharedString::from(nsh_core::t!("website.err_root"))));
            return;
        }
        if kind == "proxy" && !upstream.contains(':') {
            ed.error.set(Some(SharedString::from(nsh_core::t!(
                "website.err_upstream"
            ))));
            return;
        }
        ed.busy.set(true);
        ed.error.set(None);
        let body = json!({
            "name": name,
            "domains": domains,
            "kind": kind,
            "root_dir": root_dir,
            "upstream": upstream,
            "listen_port": port,
            "ssl_cert": ed.ssl_cert.get_untracked().trim(),
            "ssl_key": ed.ssl_key.get_untracked().trim(),
            "enabled": ed.enabled.get_untracked(),
        });
        let id = ed.id;
        let ed_done = ed.clone();
        spawn(async move {
            let res: Result<WebsiteItem, String> = match id {
                Some(id) => {
                    crate::api_put_authed::<WebsiteItem>(&format!("/api/v1/websites/{id}"), &body)
                        .await
                }
                None => crate::api_post_authed::<WebsiteItem>("/api/v1/websites", &body).await,
            };
            ed_done.busy.set(false);
            match res {
                Ok(_) => {
                    self.editor.set(None);
                    self.notice.set(Some(SharedString::from(if id.is_some() {
                        nsh_core::t!("website.updated")
                    } else {
                        nsh_core::t!("website.created")
                    })));
                    self.load();
                }
                Err(e) => ed_done.error.set(Some(SharedString::from(e))),
            }
        });
    }
}

impl Default for WebsiteState {
    fn default() -> Self {
        Self::new()
    }
}

fn kind_label(kind: &str) -> SharedString {
    if kind == "proxy" {
        SharedString::from(nsh_core::t!("website.kind_proxy"))
    } else {
        SharedString::from(nsh_core::t!("website.kind_static"))
    }
}

pub fn website_page() -> impl IntoElement {
    let state = WebsiteState::new();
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

fn body_view(state: WebsiteState) -> View {
    let items = state.items;
    let loading = state.loading;
    let error = state.error;
    let notice = state.notice;
    let loaded = state.loaded;

    let nginx_strip = dynamic(move || {
        let info = state.nginx.get();
        if info.available {
            let version = format!("Nginx {}", info.version);
            let running = info.running;
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(status_badge(version, || Tone::Success))
                .child(status_badge(
                    if running {
                        nsh_core::t!("website.nginx_running")
                    } else {
                        nsh_core::t!("website.nginx_stopped")
                    },
                    move || {
                        if running {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                ))
        } else {
            inline_alert(
                SharedString::from(nsh_core::t!("website.nginx_missing")),
                || Tone::Warning,
            )
        }
    });

    let header = table_head()
        .child(
            view()
                .w(px(180.0))
                .flex_none()
                .child(th(nsh_core::t!("website.col_name"))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(160.0))
                .child(th(nsh_core::t!("website.col_domains"))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(th(nsh_core::t!("website.col_kind"))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(th(nsh_core::t!("website.col_listen"))),
        )
        .child(
            view()
                .w(px(88.0))
                .flex_none()
                .child(th(nsh_core::t!("website.col_status"))),
        )
        .child(
            view()
                .w(px(196.0))
                .flex_none()
                .child(th(nsh_core::t!("website.col_actions"))),
        );

    let table = table_panel().child(header).child(dynamic(move || {
        let list = items.get();
        if list.is_empty() {
            if loading.get() {
                return loading_state(nsh_core::t!("website.loading"));
            }
            if loaded.get() {
                return empty_state(
                    nsh_core::t!("website.empty_title"),
                    Some(nsh_core::t!("website.empty_desc").to_string()),
                    None,
                );
            }
            return view();
        }
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .children(list.into_iter().map(|item| site_row(state, item)))
    }));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(toolbar(
            nginx_strip,
            action_group()
                .child(button_secondary_state(
                    nsh_core::t!("common.refresh"),
                    move || loading.get(),
                    move || state.load(),
                ))
                .child(button_secondary(
                    nsh_core::t!("website.create"),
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

fn site_row(state: WebsiteState, item: WebsiteItem) -> View {
    let id = item.id;
    let enabled = item.enabled;
    let edit_item = item.clone();
    let delete_item = item.clone();
    let domains = if item.domains.is_empty() {
        "—".to_string()
    } else {
        item.domains.join(", ")
    };
    let root_hint = if item.kind == "proxy" {
        format!("→ {}", item.upstream)
    } else {
        item.root_dir.clone()
    };
    let name_col = view()
        .w(px(180.0))
        .flex_none()
        .flex_col()
        .gap(px(2.0))
        .child(td(item.name.clone()))
        .child(td_muted(root_hint));

    table_row()
        .child(name_col)
        .child(view().flex_1().min_w(px(160.0)).child(td(domains)))
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(td(kind_label(&item.kind))),
        )
        .child(
            view()
                .w(px(96.0))
                .flex_none()
                .child(td(format!(":{}", item.listen_port))),
        )
        .child(view().w(px(88.0)).flex_none().child(status_badge(
            if enabled {
                nsh_core::t!("website.status_enabled")
            } else {
                nsh_core::t!("website.status_disabled")
            },
            move || {
                if enabled { Tone::Success } else { Tone::Muted }
            },
        )))
        .child(
            view()
                .w(px(196.0))
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(button_secondary_state(
                    if enabled {
                        nsh_core::t!("website.btn_disable")
                    } else {
                        nsh_core::t!("website.btn_enable")
                    },
                    move || state.busy_id.get() == id,
                    move || state.toggle(id, !enabled),
                ))
                .child(button_secondary(
                    nsh_core::t!("website.btn_edit"),
                    move || state.open_edit(edit_item.clone()),
                ))
                .child(button_danger(
                    nsh_core::t!("website.btn_delete"),
                    move || state.ask_delete(delete_item.clone()),
                )),
        )
}

fn editor_modal(state: WebsiteState, ed: WebsiteEditor) -> impl IntoElement {
    let closing = state;
    let ed_close = ed.clone();
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !ed_close.busy.get_untracked() {
            closing.editor.set(None);
        }
    });
    let cancel_btn = on_close.clone();
    let title = if ed.id.is_some() {
        nsh_core::t!("website.editor_edit")
    } else {
        nsh_core::t!("website.editor_create")
    };

    let kind_row = chip_group()
        .child(filter_chip(
            nsh_core::t!("website.kind_static").to_string(),
            {
                let kind = ed.kind;
                move || kind.get() == "static"
            },
            {
                let kind = ed.kind;
                move || kind.set("static".to_string())
            },
        ))
        .child(filter_chip(
            nsh_core::t!("website.kind_proxy").to_string(),
            {
                let kind = ed.kind;
                move || kind.get() == "proxy"
            },
            {
                let kind = ed.kind;
                move || kind.set("proxy".to_string())
            },
        ));

    let kind_is_static = ed.kind;
    let kind_is_proxy = ed.kind;
    let ed_enabled = ed.clone();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("website.field_name"),
                    text_field(
                        nsh_core::t!("website.field_name_placeholder"),
                        ed_enabled.name,
                        {
                            let name = ed_enabled.name;
                            move |v| name.set(v)
                        },
                    ),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("website.field_port"),
                    text_field(
                        nsh_core::t!("website.field_port_placeholder"),
                        ed_enabled.port,
                        {
                            let port = ed_enabled.port;
                            move |v| port.set(v)
                        },
                    ),
                    None,
                ))),
        )
        .child(field_group(
            nsh_core::t!("website.field_domains"),
            text_field(
                nsh_core::t!("website.field_domains_placeholder"),
                ed_enabled.domains,
                {
                    let domains = ed_enabled.domains;
                    move |v| domains.set(v)
                },
            ),
            Some(nsh_core::t!("website.field_domains_hint")),
        ))
        .child(field_group(
            nsh_core::t!("website.field_kind"),
            kind_row,
            None,
        ))
        .child(when(
            move || kind_is_static.get() == "static",
            move || {
                form_grid().child(form_cell(field_group(
                    nsh_core::t!("website.field_root"),
                    text_field(
                        nsh_core::t!("website.field_root_placeholder"),
                        ed_enabled.root_dir,
                        {
                            let root = ed_enabled.root_dir;
                            move |v| root.set(v)
                        },
                    ),
                    None,
                )))
            },
        ))
        .child(when(
            move || kind_is_proxy.get() == "proxy",
            move || {
                form_grid().child(form_cell(field_group(
                    nsh_core::t!("website.field_upstream"),
                    text_field(
                        nsh_core::t!("website.field_upstream_placeholder"),
                        ed_enabled.upstream,
                        {
                            let upstream = ed_enabled.upstream;
                            move |v| upstream.set(v)
                        },
                    ),
                    None,
                )))
            },
        ))
        .child(
            form_grid()
                .child(form_cell(field_group(
                    nsh_core::t!("website.field_ssl_cert"),
                    text_field("/etc/ssl/fullchain.pem".to_string(), ed_enabled.ssl_cert, {
                        let cert = ed_enabled.ssl_cert;
                        move |v| cert.set(v)
                    }),
                    None,
                )))
                .child(form_cell(field_group(
                    nsh_core::t!("website.field_ssl_key"),
                    text_field("/etc/ssl/privkey.pem".to_string(), ed_enabled.ssl_key, {
                        let key = ed_enabled.ssl_key;
                        move |v| key.set(v)
                    }),
                    None,
                ))),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(filter_chip(
                    nsh_core::t!("website.field_enabled").to_string(),
                    move || ed_enabled.enabled.get(),
                    move || ed_enabled.enabled.set(!ed_enabled.enabled.get_untracked()),
                )),
        )
        .child(when(
            {
                let err = ed.error;
                move || err.get().is_some()
            },
            {
                let err = ed.error;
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
                    nsh_core::t!("website.saving")
                } else if save_ed.id.is_some() {
                    nsh_core::t!("website.btn_save")
                } else {
                    nsh_core::t!("website.btn_create")
                }
            },
            move || busy.get(),
            move || state.submit(save_ed.clone()),
        ));

    modal_frame(
        ModalFrame::new(title, 640.0, on_close, body)
            .subtitle(SharedString::from("配置会写入 Nginx conf.d 并自动校验重载"))
            .footer(footer),
    )
}

fn delete_modal(state: WebsiteState, target: Rc<DeleteTarget>) -> impl IntoElement {
    let closing = state;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if closing.busy_id.get_untracked() == 0 {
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
                "website.delete_desc",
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
            nsh_core::t!("website.btn_confirm_delete"),
            move || state.confirm_delete(target_for_confirm.clone()),
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("website.delete_title"), 440.0, on_close, body).footer(footer),
    )
}
