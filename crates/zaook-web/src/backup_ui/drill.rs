use super::*;
use crate::hub_ui::{muted_text, paragraph, stamp};
use nsh_core::t;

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

fn verdict(status: &str) -> (String, Tone) {
    match status {
        "verified_only" => (
            t!("infra3_backup_drill_verdict_verified_only"),
            Tone::Warning,
        ),
        "succeeded" => (t!("infra3_backup_drill_verdict_passed"), Tone::Success),
        "failed" => (t!("backups.status_failed"), Tone::Danger),
        _ => (t!("common.unknown"), Tone::Muted),
    }
}

async fn load(state: BackupState, selected: Option<i64>, error: Message) {
    match crate::api_get_authed::<History>(&format!("{API}/drills")).await {
        Ok(history) => state.dialog.set(Some(Dialog::Drills {
            selected,
            history: Rc::new(history),
        })),
        Err(e) => error.set(Some(e.into())),
    }
    state.busy.set(false);
}

pub(super) fn open(state: BackupState, selected: Option<i64>) {
    if state.busy.get_untracked() {
        return;
    }
    let error = if state.dialog.with_untracked(Option::is_some) {
        state.dialog_error
    } else {
        state.error
    };
    error.set(None);
    state.dialog_notice.set(None);
    state.busy.set(true);
    spawn(load(state, selected, error));
}

fn run(state: BackupState, id: i64) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.dialog_error.set(None);
    state.dialog_notice.set(None);
    spawn(async move {
        match crate::api_post_authed::<Report>(&format!("{API}/{id}/drill"), &json!({})).await {
            Ok(report) => state.open(Dialog::Report(Rc::new(report))),
            Err(e) => state.dialog_error.set(Some(e.into())),
        }
        state.busy.set(false);
    });
}

fn set_period(state: BackupState, id: i64, days: i64, selected: Option<i64>) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.dialog_error.set(None);
    state.dialog_notice.set(None);
    spawn(async move {
        match crate::api_post_ok_authed(
            &format!("{API}/{id}/drill-schedule"),
            &json!({"interval_days":days}),
        )
        .await
        {
            Ok(()) => {
                state.dialog_notice.set(Some(
                    if days == 0 {
                        t!("infra3_backup_drill_schedule_disabled")
                    } else {
                        t!("infra3_backup_drill_schedule_saved")
                    }
                    .into(),
                ));
                load(state, selected, state.dialog_error).await;
            }
            Err(e) => {
                state.dialog_error.set(Some(e.into()));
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
        SelectItem::new("0", t!("infra3_backup_drill_sched_off")),
        SelectItem::new("1", t!("infra3_backup_drill_sched_daily")),
        SelectItem::new("7", t!("infra3_backup_drill_sched_7")),
        SelectItem::new("30", t!("infra3_backup_drill_sched_30")),
    ];
    let next = schedule.map_or_else(
        || t!("infra3_backup_drill_next_none"),
        |s| {
            t!(
                "infra3_backup_drill_next_set",
                days = s.interval_days,
                time = stamp(s.next_at)
            )
        },
    );
    let disabled = move || state.busy.get() || read_only();
    let scheduled = schedule.is_some();
    let mut controls = card().child(status_badge(next, move || {
        if scheduled { Tone::Info } else { Tone::Muted }
    }));
    if !read_only() {
        controls = controls
            .child(choice_field(
                t!("infra3_backup_drill_period"),
                period,
                options,
                disabled,
                |_| {},
            ))
            .child(
                action_group()
                    .justify_end()
                    .child(button_secondary_state(
                        move || {
                            if state.busy.get() {
                                t!("common.saving")
                            } else {
                                t!("infra3_backup_drill_save_period")
                            }
                        },
                        move || disabled() || period.get().parse::<i64>().ok() == Some(current),
                        move || {
                            if let Ok(days) = period.get_untracked().parse() {
                                set_period(state, id, days, Some(id));
                            }
                        },
                    ))
                    .child(button_primary_state(
                        move || {
                            if state.busy.get() {
                                t!("infra4_processing")
                            } else {
                                t!("infra3_backup_drill_run_now")
                            }
                        },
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
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(muted_text(t!("infra3_backup_drill_intro")))
        .child(alerts(state.dialog_error, state.dialog_notice))
        .child(dynamic(move || {
            state
                .busy
                .get()
                .then(|| muted_text(t!("infra3_backup_drill_busy")))
        }));
    if let Some(id) = selected {
        let title = state
            .items
            .with(|items| items.iter().find(|j| j.id == id).map(|j| j.name.clone()))
            .unwrap_or_default();
        body = body
            .child(paragraph(t!(
                "infra3_backup_drill_archive",
                id = id,
                name = title
            )))
            .child(controls(state, id, &history))
            .child(muted_text(t!("infra3_backup_drill_schedule_note")));
    } else {
        body = body.child(paragraph(t!(
            "infra3_backup_drill_plans_title",
            count = history.schedules.len()
        )));
        if history.schedules.is_empty() {
            body = body.child(muted_text(t!("infra3_backup_drill_plans_empty")));
        }
        for s in &history.schedules {
            let id = s.job_id;
            body = body.child(toolbar(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_col()
                    .child(td(t!(
                        "infra3_backup_drill_plan_line",
                        id = id,
                        name = s.name,
                        days = s.interval_days
                    )))
                    .child(td_muted(t!(
                        "infra3_backup_drill_next_time",
                        time = stamp(s.next_at)
                    ))),
                action_group().child(button_secondary_state(
                    move || {
                        if busy() {
                            t!("infra4_processing")
                        } else {
                            t!("infra3_backup_drill_close_plan")
                        }
                    },
                    move || busy() || read_only(),
                    move || set_period(state, id, 0, None),
                )),
            ));
        }
    }
    body = body.child(paragraph(t!("infra3_backup_drill_reports_title")));
    let mut rows = table_body().w_full().min_w(px(0.0)).flex_col();
    let mut count = 0;
    for (index, item) in history
        .items
        .iter()
        .enumerate()
        .filter(|(_, r)| selected.is_none_or(|id| id == r.job_id))
    {
        let (label, tone) = verdict(&item.status);
        let mode = if item.scheduled {
            t!("infra3_backup_drill_scheduled")
        } else {
            t!("infra3_backup_drill_manual")
        };
        count += 1;
        let reports = history.clone();
        let title = format!("#{}  {}", item.job_id, item.name);
        rows = rows.child(
            table_row()
                .w_full()
                .min_w(px(0.0))
                .items_center()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(move || theme().border)
                .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
                .child(
                    table_cell()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(4.0))
                        .child(with_tip(td(title.clone()), title))
                        .child(
                            action_group()
                                .child(td_muted(stamp(item.finished_at)))
                                .child(status_badge(mode, || Tone::Info))
                                .child(kind_badge(&item.kind)),
                        ),
                )
                .child(
                    table_cell()
                        .w(px(96.0))
                        .flex_none()
                        .child(status_badge(label, move || tone)),
                )
                .child(table_cell().w(px(120.0)).flex_none().justify_end().child(
                    button_secondary_state(
                        t!("infra3_backup_drill_view_report"),
                        busy,
                        move || {
                            state
                                .dialog
                                .set(Some(Dialog::Report(Rc::new(reports.items[index].clone()))))
                        },
                    ),
                )),
        );
    }
    body = if count > 0 {
        body.child(
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().card)
                .overflow_hidden()
                .accessibility_label(t!("infra3_backup_drill_reports_title"))
                .child(rows),
        )
    } else {
        body.child(empty_state(
            t!("infra3_backup_drill_empty_title"),
            Some(t!("infra3_backup_drill_empty_desc")),
            None,
        ))
    };
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            move || {
                if busy() {
                    t!("infra4_processing")
                } else {
                    t!("infra3_backup_drill_refresh")
                }
            },
            busy,
            move || open(state, selected),
        ));
    modal_frame(
        ModalFrame::new(
            t!("infra3_backup_drill_title"),
            680.0,
            close_handler(state),
            body,
        )
        .footer(footer),
    )
}

pub(super) fn report_modal(state: BackupState, report: Rc<Report>) -> impl IntoElement {
    let (label, tone) = verdict(&report.status);
    let mode = if report.scheduled {
        t!("infra3_backup_drill_scheduled")
    } else {
        t!("infra3_backup_drill_manual")
    };
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            action_group()
                .child(status_badge(label, move || tone))
                .child(kind_badge(&report.kind))
                .child(status_badge(mode.clone(), || Tone::Info)),
        )
        .child(paragraph(format!("#{}  {}", report.job_id, report.name)))
        .child(muted_text(t!(
            "infra3_backup_drill_report_range",
            mode = mode,
            start = stamp(report.started_at),
            end = stamp(report.finished_at)
        )))
        .child(alerts(state.dialog_error, state.dialog_notice));
    if let Some(reason) = &report.failure {
        body = body.child(inline_alert(reason.clone(), || Tone::Danger));
    }
    if !report.sha256.is_empty() {
        body = body
            .child(muted_text(t!(
                "infra3_backup_drill_report_archive",
                entries = report.entries,
                size = format_size(report.unpacked_bytes)
            )))
            .child(copyable(
                td_muted(t!("infra3_backup_drill_report_sha", sha = report.sha256)),
                "SHA-256".to_string(),
                report.sha256.clone(),
            ));
    }
    for check in &report.checks {
        body = body.child(paragraph(check.clone()));
    }
    body = body.child(
        card()
            .child(
                text(t!("infra3_backup_drill_difference_title"))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().foreground),
            )
            .child(muted_text(report.difference.clone())),
    );
    let url = format!("{}{API}/drills/{}/download", crate::api_base(), report.id);
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            t!("infra3_backup_drill_all_reports"),
            move || state.busy.get(),
            move || open(state, None),
        ))
        .child(button_primary_state(
            t!("infra3_backup_drill_download"),
            move || state.busy.get(),
            move || download(&url, state.dialog_error, state.dialog_notice),
        ));
    modal_frame(
        ModalFrame::new(
            t!("infra3_backup_drill_report_title", id = report.id),
            660.0,
            close_handler(state),
            body,
        )
        .footer(footer),
    )
}
