use super::*;
use crate::hub_ui::{muted_text, paragraph, run_status, stamp};

#[derive(Deserialize, PartialEq)]
pub(super) struct History {
    items: Vec<Report>,
    schedules: Vec<Schedule>,
}

#[derive(Deserialize, PartialEq)]
struct Schedule {
    job_id: i64,
    name: String,
    interval_days: i64,
    next_at: i64,
}

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Report {
    id: i64,
    job_id: i64,
    name: String,
    kind: String,
    scheduled: bool,
    started_at: i64,
    finished_at: i64,
    status: String,
    sha256: String,
    entries: usize,
    unpacked_bytes: u64,
    checks: Vec<String>,
    difference: String,
    failure: Option<String>,
}

fn verdict(status: &str) -> (&'static str, Tone) {
    match status {
        "verified_only" => ("仅校验，未验证导入", Tone::Warning),
        "succeeded" => ("隔离演练通过", Tone::Success),
        _ => run_status(status),
    }
}

async fn load(state: BackupState, selected: Option<i64>) {
    match crate::api_get_authed::<History>(&format!("{API}/drills")).await {
        Ok(history) => state.dialog.set(Some(Dialog::Drills {
            selected,
            history: Rc::new(history),
        })),
        Err(e) => state.error.set(Some(e.into())),
    }
    state.busy.set(false);
}

pub(super) fn open(state: BackupState, selected: Option<i64>) {
    if state.busy.get_untracked() {
        return;
    }
    state.error.set(None);
    state.busy.set(true);
    spawn(load(state, selected));
}

fn run(state: BackupState, id: i64) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.error.set(None);
    spawn(async move {
        match crate::api_post_authed::<Report>(&format!("{API}/{id}/drill"), &json!({})).await {
            Ok(report) => state.dialog.set(Some(Dialog::Report(Rc::new(report)))),
            Err(e) => state.error.set(Some(e.into())),
        }
        state.busy.set(false);
    });
}

fn set_period(state: BackupState, id: i64, days: i64, selected: Option<i64>) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.error.set(None);
    spawn(async move {
        match crate::api_post_ok_authed(
            &format!("{API}/{id}/drill-schedule"),
            &json!({"interval_days":days}),
        )
        .await
        {
            Ok(()) => {
                state.notice.set(Some(
                    if days == 0 {
                        "已关闭演练计划"
                    } else {
                        "已保存演练计划"
                    }
                    .into(),
                ));
                load(state, selected).await;
            }
            Err(e) => {
                state.error.set(Some(e.into()));
                state.busy.set(false);
            }
        }
    });
}

fn controls(state: BackupState, id: i64, history: &History) -> View {
    let schedule = history.schedules.iter().find(|s| s.job_id == id);
    let current = schedule.map_or(0, |s| s.interval_days);
    let period = signal(current.to_string());
    let options = vec![
        SelectItem::new("0", "关闭定时演练"),
        SelectItem::new("1", "每天"),
        SelectItem::new("7", "每 7 天"),
        SelectItem::new("30", "每 30 天"),
    ];
    let next = schedule.map_or_else(
        || "暂无定时演练".into(),
        |s| {
            format!(
                "已设每 {} 天一次，下次 {}",
                s.interval_days,
                stamp(s.next_at)
            )
        },
    );
    let disabled = move || state.busy.get() || read_only();
    let mut controls = card().child(muted_text(next));
    if !read_only() {
        controls = controls
            .child(choice_field(
                "计划周期（从保存时起）".into(),
                period,
                options,
                disabled,
                |_| {},
            ))
            .child(
                action_group()
                    .justify_end()
                    .child(button_secondary_state(
                        "保存周期",
                        move || disabled() || period.get().parse::<i64>().ok() == Some(current),
                        move || {
                            if let Ok(days) = period.get_untracked().parse() {
                                set_period(state, id, days, Some(id));
                            }
                        },
                    ))
                    .child(button_primary_state(
                        "立即隔离演练",
                        disabled,
                        move || run(state, id),
                    )),
            );
    }
    controls
}

pub(super) fn modal(
    state: BackupState,
    selected: Option<i64>,
    history: Rc<History>,
) -> impl IntoElement {
    let busy = move || state.busy.get();
    let mut body=view().w_full().min_w(px(0.0)).flex_col().gap(px(SECTION_GAP))
        .child(muted_text("仅在临时私有目录还原本机归档，完成后清理。不覆盖线上文件，不执行脚本；MySQL、PostgreSQL 只校验导出文件，不连接服务或导入。"))
        .child(dynamic(move||state.error.get().map(error_state)))
        .child(dynamic(move||state.busy.get().then(||muted_text("正在处理，请稍候…"))));
    if let Some(id) = selected {
        let title = state
            .items
            .with(|items| items.iter().find(|j| j.id == id).map(|j| j.name.clone()))
            .unwrap_or_default();
        body = body
            .child(paragraph(format!("归档 #{id}  {title}")))
            .child(controls(state, id, &history))
            .child(muted_text("计划只针对这一份归档，归档删除后自动停止。"));
    } else {
        body = body.child(paragraph(format!(
            "我的演练计划 · {} 项",
            history.schedules.len()
        )));
        for s in &history.schedules {
            let id = s.job_id;
            body = body.child(toolbar(
                col()
                    .child(td(format!(
                        "#{}  {} · 每 {} 天",
                        id, s.name, s.interval_days
                    )))
                    .child(td_muted(format!("下次 {}", stamp(s.next_at)))),
                action_group().child(button_secondary_state(
                    "关闭计划",
                    move || busy() || read_only(),
                    move || set_period(state, id, 0, None),
                )),
            ));
        }
    }
    body = body.child(paragraph("演练报告 · 个人最近 100 份"));
    let mut table = table_panel();
    let mut count = 0;
    for (index, item) in history
        .items
        .iter()
        .enumerate()
        .filter(|(_, r)| selected.is_none_or(|id| id == r.job_id))
    {
        let (label, tone) = verdict(&item.status);
        count += 1;
        let reports = history.clone();
        table = table.child(
            table_row()
                .child(
                    col()
                        .child(td(format!("#{}  {}", item.job_id, item.name)))
                        .child(td_muted(format!(
                            "{} · {}",
                            stamp(item.finished_at),
                            if item.scheduled { "定时" } else { "手动" }
                        ))),
                )
                .child(status_badge(label, move || tone))
                .child(button_secondary_state("查看报告", busy, move || {
                    state
                        .dialog
                        .set(Some(Dialog::Report(Rc::new(reports.items[index].clone()))))
                })),
        );
    }
    body = if count > 0 {
        body.child(table)
    } else {
        body.child(muted_text("暂无演练记录。请选择备份列表中的「演练」开始。"))
    };
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state("刷新记录", busy, move || {
            open(state, selected)
        }));
    modal_frame(ModalFrame::new("恢复演练", 680.0, close_handler(state), body).footer(footer))
}

pub(super) fn report_modal(state: BackupState, report: Rc<Report>) -> impl IntoElement {
    let (label, tone) = verdict(&report.status);
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(status_badge(label, move || tone))
        .child(paragraph(format!(
            "{} · #{}  {}",
            kind_label(&report.kind),
            report.job_id,
            report.name
        )))
        .child(muted_text(format!(
            "{} · {} 至 {}",
            if report.scheduled { "定时" } else { "手动" },
            stamp(report.started_at),
            stamp(report.finished_at)
        )))
        .child(dynamic(move || state.error.get().map(error_state)));
    if let Some(reason) = &report.failure {
        body = body.child(inline_alert(reason.clone(), || Tone::Danger));
    }
    if !report.sha256.is_empty() {
        body = body
            .child(muted_text(format!(
                "{} 个条目 · 解压后 {}",
                report.entries,
                format_size(report.unpacked_bytes)
            )))
            .child(muted_text(format!("归档 SHA-256：{}", report.sha256)));
    }
    for check in &report.checks {
        body = body.child(paragraph(check.clone()));
    }
    body = body.child(
        card()
            .child(paragraph("差异摘要"))
            .child(muted_text(report.difference.clone())),
    );
    let url = format!("{}{API}/drills/{}/download", crate::api_base(), report.id);
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            "全部记录",
            move || state.busy.get(),
            move || open(state, None),
        ))
        .child(button_primary_state(
            "下载 JSON 报告",
            move || state.busy.get(),
            move || open_url(&url),
        ));
    modal_frame(
        ModalFrame::new(
            format!("演练报告 #{}", report.id),
            660.0,
            close_handler(state),
            body,
        )
        .footer(footer),
    )
}
