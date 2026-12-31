//! Local inventory and activity reports share one page; only load the visible tab.
use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    hub_ui::{muted_text, paragraph},
    icons::{Icon, ui_icon},
    ui::{Tone, button_secondary_state, filter_chip, icon_button, status_badge, text_field},
    ui_layout::{
        action_group, chip_group, empty_state, error_state, loading_state, page_shell,
        pagination_bar, table_panel, table_row, toolbar,
    },
};

const API: &str = "/api/v1/health-center";
const PAGE_SIZE: usize = 24;

#[derive(Deserialize, PartialEq)]
struct Resource {
    kind: String,
    id: String,
    name: String,
    detail: String,
    status: String,
}

#[derive(Deserialize, PartialEq)]
struct Inventory {
    items: Vec<Resource>,
    limited: Vec<String>,
    docker_unavailable: bool,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Digest {
    date: String,
    lines: Vec<Line>,
    subscribed: Option<bool>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Line {
    kind: String,
    detail: String,
    attention: bool,
}

fn target(kind: &str) -> (&'static str, &'static str, Icon) {
    match kind {
        "website" => ("网站", "website", Icon::Website),
        "app" => ("应用", "apps", Icon::Modules),
        "database" => ("数据库", "database", Icon::Database),
        "certificate" => ("证书", "certificate", Icon::Shield),
        "container" => ("容器", "docker", Icon::Docker),
        "mail" => ("邮箱", "mail/accounts", Icon::Mail),
        "bot" => ("运维 Bot", "bots", Icon::Processes),
        "backup" => ("备份", "backups", Icon::HardDrive),
        "connection" => ("服务账号", "connections", Icon::Link),
        "alerts" => ("告警", "monitor", Icon::Bell),
        "metrics" => ("资源用量", "monitor", Icon::Monitor),
        _ => ("本机", "overview", Icon::System),
    }
}

fn state_label(status: &str) -> (&'static str, Tone) {
    match status {
        "online" => ("在线", Tone::Success),
        "enabled" => ("已启用", Tone::Info),
        "disabled" => ("已停用", Tone::Muted),
        "registered" => ("已登记", Tone::Muted),
        "valid" => ("有效期内", Tone::Success),
        "synced" => ("已同步", Tone::Success),
        "ok" => ("正常", Tone::Success),
        "running" => ("运行中", Tone::Success),
        "created" => ("已创建", Tone::Info),
        "exited" | "paused" => ("已停止", Tone::Muted),
        "completed" => ("已完成", Tone::Success),
        "critical" | "failed" | "dead" => ("异常", Tone::Danger),
        "warning" | "restarting" => ("需关注", Tone::Warning),
        _ => ("未核实", Tone::Muted),
    }
}

fn row(kind: &str, title: String, detail: String, status: Option<(&'static str, Tone)>) -> View {
    let (label, slug, icon) = target(kind);
    let mut actions = action_group();
    if let Some((text, tone)) = status {
        actions = actions.child(status_badge(text, move || tone));
    }
    let body = view()
        .flex_1()
        .min_w(px(122.0))
        .flex_col()
        .gap(px(3.0))
        .child(paragraph(title))
        .child(muted_text(detail));
    table_row()
        .flex_wrap()
        .child(ui_icon(icon, 17.0).text_color(move || theme().muted_foreground))
        .child(body)
        .child(actions.child(icon_button(
            Icon::ChevronRight,
            format!("打开{label}"),
            || false,
            || false,
            move || crate::navigate(slug),
        )))
}

fn resource_row(item: &Resource) -> View {
    let kind = target(&item.kind).0;
    let detail = &item.detail;
    let status = state_label(&item.status);
    row(
        &item.kind,
        item.name.clone(),
        format!("{kind} · {} · {detail}", item.id),
        Some(status),
    )
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    report: Signal<bool>,
    days_ago: Signal<u8>,
    query: Signal<String>,
    filter: Signal<String>,
    page: Signal<usize>,
    pending: Signal<bool>,
    error: Signal<Option<SharedString>>,
    inventory: Signal<Option<Inventory>>,
    digest: Signal<Option<Digest>>,
}

impl State {
    fn load(self, report: bool, days: u8) {
        if self.pending.get_untracked() {
            return;
        }
        self.report.set(report);
        self.days_ago.set(days);
        self.pending.set(true);
        self.error.set(None);
        self.page.set(0);
        self.filter.set(String::new());
        self.inventory.set(None);
        self.digest.set(None);
        crate::spawn_root(self.owner, async move {
            let result = if report {
                crate::api_get_authed(&format!("{API}/daily?days_ago={days}"))
                    .await
                    .map(|data| self.digest.set(Some(data)))
            } else {
                let q = self
                    .query
                    .with_untracked(|s| crate::encode_segment(s.trim()));
                crate::api_get_authed(&format!("{API}/resources?q={q}"))
                    .await
                    .map(|data| self.inventory.set(Some(data)))
            };
            if let Err(err) = result {
                self.error.set(Some(err.into()));
            }
            self.pending.set(false);
        });
    }

    fn subscribe(self, enabled: bool) {
        if self.pending.get_untracked() {
            return;
        }
        self.pending.set(true);
        self.error.set(None);
        crate::spawn_root(self.owner, async move {
            let result = crate::api_put_authed::<serde_json::Value>(
                "/api/v1/events/daily-subscription",
                &json!({"enabled":enabled}),
            )
            .await;
            match result {
                Ok(_) => self.digest.update(|digest| {
                    if let Some(value) = digest {
                        value.subscribed = Some(enabled);
                    }
                }),
                Err(err) => self.error.set(Some(err.into())),
            }
            self.pending.set(false);
        });
    }

    fn inventory_panel(self, data: &Inventory) -> View {
        let filter = self.filter.get();
        let mut groups = std::collections::BTreeMap::new();
        for item in &data.items {
            *groups.entry(item.kind.clone()).or_insert(0usize) += 1;
        }
        let mut chips = chip_group();
        let total = data.items.len();
        let filtered = groups.get(&filter).copied().unwrap_or(total);
        if total > 0 {
            chips = chips.child(filter_chip(
                format!("全部 {total}"),
                move || self.filter.with(String::is_empty),
                move || {
                    self.page.set(0);
                    self.filter.set(String::new());
                },
            ));
        }
        for (kind, count) in groups {
            let active = filter == kind;
            chips = chips.child(filter_chip(
                format!("{} {count}", target(&kind).0),
                move || active,
                move || {
                    self.page.set(0);
                    self.filter.set(kind.clone());
                },
            ));
        }
        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(chips);
        if data.docker_unavailable {
            panel = panel.child(muted_text("未能读取 Docker，其他资源仍可查看。"));
        }
        if !data.limited.is_empty() {
            let names = data
                .limited
                .iter()
                .map(|s| target(s).0)
                .collect::<Vec<_>>()
                .join("、");
            panel = panel.child(muted_text(format!(
                "{names}各显示前 200 条，请输入关键词缩小范围。"
            )));
        }
        if filtered == 0 {
            return panel.child(empty_state(
                "没有匹配的资源",
                Some("更换关键词后重新搜索。".into()),
                None,
            ));
        }
        let page = self.page.get().min((filtered - 1) / PAGE_SIZE);
        let start = page * PAGE_SIZE;
        let rows = data
            .items
            .iter()
            .filter(|r| filter.is_empty() || filter == r.kind)
            .skip(start)
            .take(PAGE_SIZE);
        panel = panel.child(table_panel().children(rows.map(resource_row)));
        if filtered > PAGE_SIZE {
            let end = (start + PAGE_SIZE).min(filtered);
            panel = panel.child(pagination_bar(
                format!("{}–{end} / {filtered}", start + 1),
                action_group()
                    .child(button_secondary_state(
                        "上一页",
                        move || page == 0,
                        move || self.page.set(page.saturating_sub(1)),
                    ))
                    .child(button_secondary_state(
                        "下一页",
                        move || end == filtered,
                        move || self.page.set(page + 1),
                    )),
            ));
        }
        panel
    }

    fn report_panel(self, digest: &Digest) -> View {
        let mut controls = action_group();
        if let Some(on) = digest.subscribed {
            controls = controls.child(button_secondary_state(
                if on {
                    "取消站内订阅"
                } else {
                    "订阅站内日报"
                },
                move || self.pending.get(),
                move || self.subscribe(!on),
            ));
        }
        let mut panel = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .child(toolbar(
                paragraph(format!("{} · UTC+8", digest.date)),
                controls,
            ));
        if digest.subscribed == Some(true) {
            panel = panel.child(muted_text("每日零点汇总前一天的记录，发送到个人站内通知。"));
        }
        if digest.lines.is_empty() {
            return panel.child(empty_state("暂无可查看的日报项目", None, None));
        }
        panel
            .child(table_panel().children(digest.lines.iter().map(|line| {
                row(
                    &line.kind,
                    target(&line.kind).0.to_string(),
                    line.detail.clone(),
                    line.attention.then_some(("需关注", Tone::Warning)),
                )
            })))
            .child(muted_text(
                "按已留存记录统计；删除或过期的数据不计入，归档完成不代表已验证恢复。",
            ))
    }
}

pub(crate) fn page(wide: Memo<bool>) -> View {
    let st = State {
        owner: Owner::current(),
        report: signal(false),
        days_ago: signal(0),
        query: signal(String::new()),
        filter: signal(String::new()),
        page: signal(0),
        pending: signal(false),
        error: signal(None),
        inventory: signal(None),
        digest: signal(None),
    };
    st.load(false, 0);
    let busy = move || st.pending.get();
    let tabs = chip_group()
        .child(filter_chip(
            "资源清单".into(),
            move || !st.report.get(),
            move || st.load(false, 0),
        ))
        .child(filter_chip(
            "运维日报".into(),
            move || st.report.get(),
            move || st.load(true, 0),
        ));
    let actions = dynamic(move || {
        if st.report.get() {
            action_group()
                .child(button_secondary_state(
                    "前一天",
                    move || busy() || st.days_ago.get() >= 30,
                    move || st.load(true, st.days_ago.get_untracked() + 1),
                ))
                .child(button_secondary_state(
                    "今天",
                    move || busy() || st.days_ago.get() == 0,
                    move || st.load(true, 0),
                ))
                .child(button_secondary_state(
                    "后一天",
                    move || busy() || st.days_ago.get() == 0,
                    move || st.load(true, st.days_ago.get_untracked().saturating_sub(1)),
                ))
                .child(icon_button(
                    Icon::Refresh,
                    "刷新日报".into(),
                    || false,
                    busy,
                    move || st.load(true, st.days_ago.get_untracked()),
                ))
        } else {
            action_group()
                .child(
                    view()
                        .w(move || px(if wide.get() { 280.0 } else { 180.0 }))
                        .child(
                            text_field("搜索名称或域名".into(), st.query, move |s| {
                                st.query.set(s)
                            })
                            .on_submit(move |_: &str| st.load(false, 0)),
                        ),
                )
                .child(icon_button(
                    Icon::Search,
                    "搜索资源".into(),
                    || false,
                    busy,
                    move || st.load(false, 0),
                ))
                .child(icon_button(
                    Icon::Refresh,
                    "清空搜索并刷新".into(),
                    || false,
                    busy,
                    move || {
                        st.query.set(String::new());
                        st.load(false, 0);
                    },
                ))
        }
    });
    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(toolbar(tabs, actions))
            .child(dynamic(move || st.error.get().map(error_state)))
            .child(dynamic(move || {
                if let Some(panel) = st.digest.with(|d| d.as_ref().map(|d| st.report_panel(d))) {
                    return panel;
                }
                if let Some(panel) = st
                    .inventory
                    .with(|data| data.as_ref().map(|d| st.inventory_panel(d)))
                {
                    return panel;
                }
                if busy() {
                    return loading_state("正在汇总已授权的记录…");
                }
                view()
            })),
    )
}
