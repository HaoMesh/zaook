//! 网站管理页：Nginx 站点列表、创建 / 编辑、启停与删除。
//!
//! 布局遵循 `docs/ui-spec.md`：`page_shell` + `toolbar` + `table_panel` 系列，
//! 弹窗统一使用 `modal_frame`。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::{Value, json};

mod details;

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
    #[serde(default)]
    pub settings: Option<details::Settings>,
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

#[derive(Clone, Copy, PartialEq)]
struct WebsiteEditor {
    draft: details::Draft,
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
            draft: details::Draft::new(item.and_then(|s| s.settings.as_ref())),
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

    fn payload(self) -> Result<Value, String> {
        let name = self.name.get_untracked().trim().to_ascii_lowercase();
        if !(2..=32).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(t!("website.err_name"));
        }
        let domains: Vec<String> = self
            .domains
            .get_untracked()
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        if domains.is_empty() {
            return Err(t!("website.err_domains"));
        }
        let raw = self.port.get_untracked();
        let port = if raw.trim().is_empty() {
            80
        } else {
            raw.trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| t!("website.err_port"))?
        };
        let kind = self.kind.get_untracked();
        let root = self.root_dir.get_untracked();
        let upstream = self.upstream.get_untracked();
        if kind == "static" && !root.trim().starts_with('/') {
            return Err(t!("website.err_root"));
        }
        if kind == "proxy" && !upstream.contains(':') {
            return Err(t!("website.err_upstream"));
        }
        Ok(json!({
            "id":self.id.unwrap_or_default(),"name":name,"domains":domains,"kind":kind,
            "root_dir":root.trim(),"upstream":upstream.trim(),"listen_port":port,
            "ssl_cert":self.ssl_cert.get_untracked().trim(),"ssl_key":self.ssl_key.get_untracked().trim(),
            "enabled":self.enabled.get_untracked(),"settings":self.draft.payload(),
        }))
    }
}

#[derive(Clone, Copy)]
pub struct WebsiteState {
    owner: Owner,
    pub items: Signal<Vec<WebsiteItem>>,
    pub nginx: Signal<NginxInfo>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub notice: Signal<Option<SharedString>>,
    pub loaded: Signal<bool>,
    editor: Signal<Option<Rc<WebsiteItem>>>,
    pub confirm: Signal<Option<Rc<DeleteTarget>>>,
    pub busy_id: Signal<i64>,
}

impl WebsiteState {
    pub fn new() -> Self {
        Self {
            owner: Owner::current(),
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
        crate::spawn_root(self.owner, async move {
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
        self.editor.set(Some(Rc::new(WebsiteItem::default())));
    }

    fn open_edit(self, item: Rc<WebsiteItem>) {
        self.notice.set(None);
        self.editor.set(Some(item));
    }

    fn ask_delete(self, target: Rc<DeleteTarget>) {
        self.confirm.set(Some(target));
    }

    fn toggle(self, id: i64, enable: bool) {
        if self.busy_id.get_untracked() != 0 {
            return;
        }
        self.busy_id.set(id);
        self.notice.set(None);
        crate::spawn_root(self.owner, async move {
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
        crate::spawn_root(self.owner, async move {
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
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                ed.error.set(Some(e.into()));
                return;
            }
        };
        ed.busy.set(true);
        ed.error.set(None);
        let id = ed.id;
        crate::spawn_root(self.owner, async move {
            let res: Result<WebsiteItem, String> = match id {
                Some(id) => {
                    crate::api_put_authed::<WebsiteItem>(
                        &format!("/api/v1/website/{id}/config"),
                        &body,
                    )
                    .await
                }
                None => crate::api_post_authed::<WebsiteItem>("/api/v1/websites", &body).await,
            };
            ed.busy.set(false);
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
                Err(e) => ed.error.set(Some(SharedString::from(e))),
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
    page_view(state)
}

fn page_view(state: WebsiteState) -> impl IntoElement {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.editor.get().map(|item| {
                let ed = WebsiteEditor::new((item.id != 0).then_some(item.as_ref()));
                editor_modal(state, ed)
            })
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

    let compact = computed(|| window().width.0 < 1240.0);
    let header = when(
        move || !compact.get(),
        move || {
            table_head()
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
                )
        },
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
        view().w_full().min_w(px(0.0)).flex_col().children(
            list.into_iter()
                .map(|item| site_row(state, item, compact.get())),
        )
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

fn site_row(state: WebsiteState, item: WebsiteItem, compact: bool) -> View {
    let item = Rc::new(item);
    let id = item.id;
    let enabled = item.enabled;
    let edit_item = item.clone();
    let delete_item = Rc::new(DeleteTarget {
        id,
        name: item.name.clone(),
    });
    let actions = action_group()
        .child(button_secondary_state(
            if enabled {
                t!("website.btn_disable")
            } else {
                t!("website.btn_enable")
            },
            move || state.busy_id.get() == id,
            move || state.toggle(id, !enabled),
        ))
        .child(button_secondary(t!("website.btn_edit"), move || {
            state.open_edit(edit_item.clone())
        }))
        .child(button_danger(t!("website.btn_delete"), move || {
            state.ask_delete(delete_item.clone())
        }));
    let status = status_badge(
        if enabled {
            t!("website.status_enabled")
        } else {
            t!("website.status_disabled")
        },
        move || if enabled { Tone::Success } else { Tone::Muted },
    );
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
    if compact {
        return table_row()
            .flex_col()
            .items_start()
            .gap(px(6.0))
            .child(action_group().child(td(item.name.clone())).child(status))
            .child(td_muted(format!(
                "{} · {} :{}",
                kind_label(&item.kind),
                domains,
                item.listen_port
            )))
            .child(td_muted(root_hint))
            .child(actions);
    }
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
        .child(view().w(px(88.0)).flex_none().child(status))
        .child(view().w(px(196.0)).flex_none().child(actions))
}

fn editor_modal(state: WebsiteState, ed: WebsiteEditor) -> impl IntoElement {
    let busy = ed.busy;
    let on_close: Rc<dyn Fn()> = Rc::new(move || {
        if !busy.get_untracked() {
            state.editor.set(None);
        }
    });
    let cancel_btn = on_close.clone();
    let title = if ed.id.is_some() {
        format!(
            "{} · {}",
            t!("website.editor_edit"),
            ed.name.get_untracked()
        )
    } else {
        t!("website.editor_create")
    };

    let footer = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(dynamic(move || ed.error.get().map(error_state)))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    t!("common.cancel"),
                    move || busy.get(),
                    move || cancel_btn(),
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("website.saving")
                        } else if ed.id.is_some() {
                            t!("website.btn_save")
                        } else {
                            t!("website.btn_create")
                        }
                    },
                    move || busy.get(),
                    move || state.submit(ed),
                )),
        );
    modal_frame(
        ModalFrame::new(title, 780.0, on_close, details::tabs(ed))
            .subtitle(t!("website.editor_hint"))
            .footer(footer),
    )
}

fn basic_tab(ed: WebsiteEditor) -> View {
    let input = |label: String, placeholder: String, value: Signal<String>| {
        form_cell(field_group(
            label,
            text_field(placeholder, value, move |v| value.set(v)),
            None,
        ))
    };
    let kinds = chip_group()
        .child(filter_chip(
            t!("website.kind_static"),
            move || ed.kind.get() == "static",
            move || ed.kind.set("static".into()),
        ))
        .child(filter_chip(
            t!("website.kind_proxy"),
            move || ed.kind.get() == "proxy",
            move || ed.kind.set("proxy".into()),
        ));
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            form_grid()
                .child(input(
                    t!("website.field_name"),
                    t!("website.field_name_placeholder"),
                    ed.name,
                ))
                .child(input(
                    t!("website.field_port"),
                    t!("website.field_port_placeholder"),
                    ed.port,
                )),
        )
        .child(field_group(
            t!("website.field_domains"),
            text_field(
                t!("website.field_domains_placeholder"),
                ed.domains,
                move |v| ed.domains.set(v),
            ),
            Some(t!("website.field_domains_hint")),
        ))
        .child(field_group(t!("website.field_kind"), kinds, None))
        .child(dynamic(move || {
            form_grid().child(if ed.kind.get() == "static" {
                input(
                    t!("website.field_root"),
                    t!("website.field_root_placeholder"),
                    ed.root_dir,
                )
            } else {
                input(
                    t!("website.field_upstream"),
                    t!("website.field_upstream_placeholder"),
                    ed.upstream,
                )
            })
        }))
        .child(
            form_grid()
                .child(input(
                    t!("website.field_ssl_cert"),
                    "/etc/ssl/fullchain.pem".into(),
                    ed.ssl_cert,
                ))
                .child(input(
                    t!("website.field_ssl_key"),
                    "/etc/ssl/privkey.pem".into(),
                    ed.ssl_key,
                )),
        )
        .child(chip_group().child(filter_chip(
            t!("website.field_enabled"),
            move || ed.enabled.get(),
            move || ed.enabled.update(|v| *v = !*v),
        )))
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

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[component]
    fn WebsiteSurface() -> impl IntoElement {
        let state = WebsiteState::new();
        state.items.set(vec![WebsiteItem {
            id: 7,
            name: "demo".into(),
            domains: vec!["demo.test".into()],
            root_dir: "/srv/www".into(),
            listen_port: 80,
            kind: "static".into(),
            ..WebsiteItem::default()
        }]);
        page_view(state)
    }

    #[test]
    fn detail_tabs_and_rule_controls_work_at_both_widths() {
        for width in [390.0, 1366.0] {
            let size = Size::new(Points(width), Points(800.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<WebsiteSurface>(|| ()));
            let mut mounted = core.commit().unwrap().items;
            for (button, expected) in [
                ("website.btn_edit", "website.field_domains"),
                ("website.rewrite", "website.rewrite_rule"),
                ("website.kind_proxy", "website.proxy_add"),
                ("website.proxy_add", "website.host"),
                ("website.redirect", "website.redirect_add"),
                ("website.redirect_add", "302"),
                ("website.hotlink", "website.deny_code"),
                ("website.logs", "website.access_switch"),
                ("website.config", "website.extra"),
                ("website.basic", "website.field_ssl_cert"),
            ] {
                let mut node = mounted
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Text { id, text, .. } if text.text.ends_with(button) => {
                            Some(*id)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {button} at {width}"));
                while !core.listens(node, EventKind::Press) {
                    node = mounted
                        .iter()
                        .rev()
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
                assert!(changes.iter().any(|item|matches!(item,MountItem::Text{text,..} if text.text.contains(expected))),"{button} -> {expected} at {width}");
                mounted.extend(changes);
            }
        }
    }
}
