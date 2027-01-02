//! 健康中心：只读检查页，按权限展示有界证据与对应模块入口。
use nsh_base::{table, table_body, table_cell, table_head, table_header, table_row, theme};
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::{
    command_ui::bridge_plain,
    hub_ui::stamp,
    icons::Icon,
    pages::feedback::{busy_label, labeled_icon_button, with_text_tooltip},
    ui::{Tone, button_secondary_state, filter_chip, status_badge},
    ui_layout::{action_group, empty_state, error_state, loading_state, page_shell, th, toolbar},
};

const API: &str = "/api/v1/health-center";

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct HealthCheck {
    id: String,
    title: String,
    status: String,
    detail: String,
    checked_at: i64,
}

#[derive(Deserialize)]
struct Report {
    items: Vec<HealthCheck>,
}

#[derive(Clone, Copy)]
struct HealthState {
    owner: Owner,
    items: Signal<Vec<HealthCheck>>,
    loading: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    only_abnormal: Signal<bool>,
}

impl HealthState {
    fn new(owner: Owner) -> Self {
        let notice = signal(None);
        bridge_plain(notice, Tone::Success);
        Self {
            owner,
            items: signal(Vec::new()),
            loading: signal(false),
            error: signal(None),
            notice,
            only_abnormal: signal(false),
        }
    }

    fn load(self, refresh: bool) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            match crate::api_get_authed::<Report>(API).await {
                Ok(report) => {
                    self.items.set(report.items);
                    if refresh {
                        self.notice
                            .set(Some(nsh_core::t!("core5_health_refreshed").into()));
                    }
                }
                Err(error) => self.error.set(Some(error.into())),
            }
            self.loading.set(false);
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warning,
    Critical,
    Disabled,
    Unknown,
}

impl Status {
    fn parse(raw: &str) -> Self {
        match raw {
            "ok" => Self::Ok,
            "warning" => Self::Warning,
            "critical" => Self::Critical,
            "disabled" => Self::Disabled,
            _ => Self::Unknown,
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::Ok => Tone::Success,
            Self::Warning => Tone::Warning,
            Self::Critical => Tone::Danger,
            Self::Disabled => Tone::Danger,
            Self::Unknown => Tone::Muted,
        }
    }

    fn label(self) -> String {
        t!(match self {
            Self::Ok => "servers_ui.status_ok",
            Self::Warning => "core6_status_attention",
            Self::Critical => "servers_ui.status_error",
            Self::Disabled => "servers_ui.status_disabled",
            Self::Unknown => "servers_ui.status_unknown",
        })
    }
}

fn module_link(id: &str) -> Option<&'static str> {
    match id {
        "system.health.read" => Some("settings"),
        "metrics.read" | "disk.usage.read" | "disk.inodes.read" => Some("monitor"),
        "services.list" | "services.dependencies.read" | "service.logs.read" => Some("services"),
        "processes.list" | "ports.list" => Some("processes"),
        "website.health.read" => Some("website"),
        "docker.usage.read" => Some("docker"),
        "firewall.status.read" => Some("firewall"),
        "ssh.status.read" => Some("ssh"),
        "backup.status.read" => Some("backups"),
        "certificates.expiry.read" => Some("certificate"),
        "apps.status.read" => Some("apps"),
        "connections.status.read" => Some("connections"),
        _ => None,
    }
}

/// 用户可直接打开的模块页；分组来自检查 ID，不依赖后端返回的路径。
fn check_row(item: HealthCheck) -> impl IntoElement {
    let status = Status::parse(&item.status);
    let badge = status_badge(status.label(), move || status.tone());
    let jump = if status == Status::Disabled && item.id != "connections.status.read" {
        Some("apps")
    } else {
        module_link(&item.id)
    };
    let hint = match item.id.as_str() {
        "ports.list" => "core6_health_open_ports",
        "service.logs.read" => "core6_health_open_service_logs",
        "services.dependencies.read" => "core6_health_open_dependencies",
        _ => "core6_health_open_module",
    };
    let title = SharedString::from(item.title);
    let detail = SharedString::from(item.detail);
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(with_text_tooltip(
            text(title.clone())
                .max_w_full()
                .truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
            title,
        ))
        .child(with_text_tooltip(
            text(detail.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
            detail,
        ))
        .child(
            text(t!("core6_health_checked_at", time = stamp(item.checked_at)))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    let mut row = table_row()
        .items_start()
        .gap(px(10.0))
        .px(px(12.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .flex_1()
                .min_w(px(200.0))
                .flex_col()
                .gap(px(4.0))
                .child(body),
        )
        .child(table_cell().flex_none().child(badge));
    if let Some(target) = jump {
        row = row.child(table_cell().flex_none().child(labeled_icon_button(
            Icon::ChevronRight,
            t!(if target == "apps" {
                "core6_health_open_apps"
            } else {
                hint
            }),
            || false,
            || false,
            move || crate::navigate(target),
        )));
    }
    row
}

pub(crate) fn page(_wide: Memo<bool>) -> impl IntoElement {
    let owner = Owner::current();
    let state = HealthState::new(owner);
    state.load(false);
    let busy = move || state.loading.get();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(toolbar(
            view().min_w(px(0.0)).max_w_full().child(
                text(t!("core6_health_cache_hint"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            ),
            action_group().child(button_secondary_state(
                busy_label(
                    nsh_core::t!("common.refresh"),
                    nsh_core::t!("core5_refreshing"),
                    busy,
                ),
                busy,
                move || state.load(true),
            )),
        ))
        .child(dynamic(move || state.error.get().map(error_state)))
        .child(dynamic(move || {
            if state.loading.get() && state.items.with(|items| items.is_empty()) {
                return loading_state(t!("core6_health_loading")).into_element();
            }
            let items = state.items.get();
            if items.is_empty() {
                if state.error.with(Option::is_some) {
                    return view().into_element();
                }
                return empty_state(
                    t!("core6_health_empty"),
                    Some(t!("core6_health_empty_desc")),
                    Some(
                        button_secondary_state(nsh_core::t!("common.refresh"), busy, move || {
                            state.load(true)
                        })
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let (mut ok, mut warn, mut crit, mut unknown, mut disabled) = (0, 0, 0, 0, 0);
            for item in &items {
                match Status::parse(&item.status) {
                    Status::Ok => ok += 1,
                    Status::Warning => warn += 1,
                    Status::Critical => crit += 1,
                    Status::Disabled => disabled += 1,
                    Status::Unknown => unknown += 1,
                }
            }
            let summary = toolbar(
                action_group()
                    .gap(px(8.0))
                    .child(status_badge(format!("{} {ok}", Status::Ok.label()), || {
                        Tone::Success
                    }))
                    .child(status_badge(
                        format!("{} {warn}", Status::Warning.label()),
                        || Tone::Warning,
                    ))
                    .child(status_badge(
                        format!("{} {crit}", Status::Critical.label()),
                        || Tone::Danger,
                    ))
                    .child(status_badge(
                        format!("{} {unknown}", Status::Unknown.label()),
                        || Tone::Muted,
                    ))
                    .child(status_badge(
                        format!("{} {disabled}", Status::Disabled.label()),
                        || Tone::Danger,
                    )),
                filter_chip(
                    t!("core6_health_only_abnormal"),
                    move || state.only_abnormal.get(),
                    move || state.only_abnormal.update(|v| *v = !*v),
                ),
            );
            let only_abnormal = state.only_abnormal.get();
            let filtered: Vec<HealthCheck> = if only_abnormal {
                items
                    .into_iter()
                    .filter(|item| Status::parse(&item.status) != Status::Ok)
                    .collect()
            } else {
                items
            };
            if filtered.is_empty() {
                return view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(summary)
                    .child(empty_state(
                        t!("core6_health_all_ok"),
                        None,
                        Some(
                            button_secondary_state(
                                t!("ops.filter_all"),
                                || false,
                                move || state.only_abnormal.set(false),
                            )
                            .into_element(),
                        ),
                    ))
                    .into_element();
            }
            let mut rows = table_body();
            for item in filtered {
                rows = rows.child(check_row(item));
            }
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(summary)
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().card)
                        .overflow_hidden()
                        .child(
                            table()
                                .w_full()
                                .accessibility_label(t!("nav.health_center"))
                                .child(
                                    table_header().child(
                                        table_row()
                                            .h(px(34.0))
                                            .items_center()
                                            .gap(px(10.0))
                                            .px(px(12.0))
                                            .border_b_1()
                                            .border_color(move || theme().border)
                                            .bg(move || theme().background)
                                            .child(
                                                table_head()
                                                    .flex_1()
                                                    .min_w(px(200.0))
                                                    .child(th(t!("core6_health_col_check"))),
                                            )
                                            .child(
                                                table_head()
                                                    .flex_none()
                                                    .child(th(t!("core6_health_col_status"))),
                                            )
                                            .child(
                                                table_head()
                                                    .flex_none()
                                                    .child(th(t!("core6_health_col_action"))),
                                            ),
                                    ),
                                )
                                .child(rows),
                        ),
                )
                .into_element()
        }))
        .w_full()
        .min_w(px(0.0))
        .flex_col();
    page_shell(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_tones_and_module_links_cover_known_checks() {
        assert_eq!(Status::parse("ok").tone(), Tone::Success);
        assert_eq!(Status::parse("warning").tone(), Tone::Warning);
        assert_eq!(Status::parse("critical").tone(), Tone::Danger);
        assert_eq!(Status::parse("unknown").tone(), Tone::Muted);
        assert_eq!(Status::parse("disabled").tone(), Tone::Danger);
        assert_eq!(module_link("disk.inodes.read"), Some("monitor"));
        assert_eq!(module_link("backup.status.read"), Some("backups"));
        assert_eq!(module_link("connections.status.read"), Some("connections"));
        assert_eq!(module_link("ports.list"), Some("processes"));
        assert_eq!(module_link("service.logs.read"), Some("services"));
        assert_eq!(module_link("not.a.check"), None);
    }
}
