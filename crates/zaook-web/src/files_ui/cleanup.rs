use std::collections::BTreeMap;
use std::rc::Rc;

use super::scan;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct CleanupItem {
    pub(super) path: String,
    pub(super) name: String,
    pub(super) allocated: u64,
    #[allow(dead_code)]
    pub(super) apparent: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) files: u64,
    #[serde(default)]
    pub(super) is_dir: bool,
    #[serde(default)]
    pub(super) reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct CleanupGroup {
    pub(super) id: String,
    pub(super) total_allocated: u64,
    #[allow(dead_code)]
    pub(super) total_apparent: u64,
    pub(super) item_count: usize,
    #[serde(default)]
    pub(super) items: Vec<CleanupItem>,
}

fn group_label(id: &str) -> String {
    match id {
        "cache" => nsh_core::t!("files_ui.cleanup_group_cache"),
        "build" => nsh_core::t!("files_ui.cleanup_group_build"),
        "toolchain" => nsh_core::t!("files_ui.cleanup_group_toolchain"),
        "code" => nsh_core::t!("files_ui.cleanup_group_code"),
        "media" => nsh_core::t!("files_ui.cleanup_group_media"),
        _ => id.to_string(),
    }
}

fn is_group_all_selected(group: &CleanupGroup, pending: &BTreeMap<String, u64>) -> bool {
    !group.items.is_empty()
        && group
            .items
            .iter()
            .all(|item| pending.contains_key(&item.path))
}

fn toggle_group_selection(group: &CleanupGroup, pending: &mut BTreeMap<String, u64>) {
    if is_group_all_selected(group, pending) {
        for item in &group.items {
            pending.remove(&item.path);
        }
    } else {
        for item in &group.items {
            if item.path != "/" {
                pending.insert(item.path.clone(), item.allocated);
            }
        }
    }
}

fn pending_summary(pending: &BTreeMap<String, u64>) -> (usize, u64) {
    let total = pending
        .values()
        .fold(0u64, |acc, size| acc.saturating_add(*size));
    (pending.len(), total)
}

fn group_card(pending: Signal<BTreeMap<String, u64>>, group: CleanupGroup) -> View {
    let title = group_label(&group.id);
    let meta = nsh_core::t!(
        "files_ui.cleanup_group_meta",
        count = group.item_count,
        size = fmt_bytes(group.total_allocated)
    );
    let group_for_state = group.clone();
    let group_for_toggle = group.clone();
    let items = group.items;

    let all_selected = move || pending.with(|m| is_group_all_selected(&group_for_state, m));

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .justify_between()
                .gap(px(8.0))
                .child(
                    nsh_core::prelude::view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(heading(title))
                        .child(hint(meta)),
                )
                .child(small_button(
                    move || {
                        if all_selected() {
                            nsh_core::t!("files_ui.cleanup_unselect_group")
                        } else {
                            nsh_core::t!("files_ui.cleanup_select_group")
                        }
                    },
                    move || {
                        pending.update(|map| toggle_group_selection(&group_for_toggle, map));
                    },
                )),
        )
        .child(nsh_core::prelude::view().flex_col().child(each(
            move || items.clone(),
            |item: &CleanupItem| item.path.clone(),
            move |item, _| {
                let checked =
                    move || item.with(|entry| pending.with(|m| m.contains_key(&entry.path)));
                let kind_str =
                    item.with_untracked(|entry| if entry.is_dir { "dir" } else { "file" });
                let name_for_icon = item.with_untracked(|entry| entry.name.clone());
                let reason = item.with_untracked(|entry| entry.reason.clone());
                nsh_base::checkbox()
                    .checked(checked)
                    .disabled(move || item.with(|entry| entry.path == "/"))
                    .on_change(move |enabled: &bool| {
                        let entry = item.get_untracked();
                        pending.update(|map| {
                            if *enabled {
                                map.insert(entry.path, entry.allocated);
                            } else {
                                map.remove(&entry.path);
                            }
                        });
                    })
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .py(px(8.0))
                    .gap(px(8.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .hover(|style| style.bg(move || theme().accent))
                    .child(
                        nsh_core::prelude::view()
                            .w(px(16.0))
                            .h(px(16.0))
                            .flex_none()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(move || theme().input)
                            .items_center()
                            .justify_center()
                            .bg(move || {
                                if checked() {
                                    theme().primary
                                } else {
                                    theme().background
                                }
                            })
                            .child(when(checked, || {
                                text(nsh_core::t!("files_ui.check"))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().primary_foreground)
                            })),
                    )
                    .child(crate::icons::file_icon(&name_for_icon, kind_str, 15.0))
                    .child(
                        nsh_core::prelude::view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                nsh_core::prelude::view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child(
                                        text(move || item.get().name)
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(when(
                                        {
                                            let reason = reason.clone();
                                            move || !reason.is_empty()
                                        },
                                        move || {
                                            let reason = reason.clone();
                                            status_badge(reason, || Tone::Info)
                                        },
                                    )),
                            )
                            .child(
                                text(move || item.get().path)
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    )
                    .child(hint(move || item.with(|entry| fmt_bytes(entry.allocated))))
            },
        )))
}

fn selected_panel(state: Files) -> View {
    let pending = state.scan.pending;
    let busy = state.busy;
    let review_state = state.clone();
    let remove_label = nsh_core::t!("files_ui.cleanup_remove_item");

    card()
        .w(px(300.0))
        .max_w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(heading(nsh_core::t!("files_ui.cleanup_selected_title")))
        .child(hint(move || {
            pending.with(|map| {
                let (count, total) = pending_summary(map);
                if count == 0 {
                    nsh_core::t!("files_ui.cleanup_selected_empty")
                } else {
                    nsh_core::t!(
                        "files_ui.cleanup_selected_summary",
                        count = count,
                        size = fmt_bytes(total)
                    )
                }
            })
        }))
        .child(when(
            move || !pending.with(BTreeMap::is_empty),
            move || {
                let remove_label = remove_label.clone();
                scroll().w_full().min_w(px(0.0)).max_h(px(360.0)).child(
                    nsh_core::prelude::view().flex_col().child(each(
                        move || {
                            pending.with(|m| {
                                m.iter().map(|(k, v)| (k.clone(), *v)).collect::<Vec<_>>()
                            })
                        },
                        |item: &(String, u64)| item.0.clone(),
                        move |item, _| {
                            let remove_label = remove_label.clone();
                            nsh_core::prelude::view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .py(px(6.0))
                                .border_b_1()
                                .border_color(move || theme().border)
                                .child(
                                    text(move || item.get().0)
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(move || theme().foreground),
                                )
                                .child(hint(move || fmt_bytes(item.get().1)))
                                .child(
                                    button()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .flex_none()
                                        .rounded(px(6.0))
                                        .flex_row()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(move || theme().accent))
                                        .accessibility_label(remove_label)
                                        .on_press(move || {
                                            let path = item.with_untracked(|entry| entry.0.clone());
                                            pending.update(|map| {
                                                map.remove(&path);
                                            });
                                        })
                                        .child(
                                            text("×")
                                                .text_size(px(13.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                        },
                    )),
                )
            },
        ))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    nsh_core::t!("files_ui.clear"),
                    move || pending.with(BTreeMap::is_empty),
                    move || pending.set(BTreeMap::new()),
                ))
                .child(button_danger_outline(
                    nsh_core::t!("files_ui.review"),
                    move || busy.get() || pending.with(BTreeMap::is_empty),
                    move || review(review_state.clone()),
                )),
        )
}

pub(super) fn view(state: Files, report: Rc<scan::Report>) -> View {
    let pending = state.scan.pending;
    let groups = report.cleanup_groups.clone();
    let left = if groups.is_empty() {
        nsh_core::prelude::view()
            .flex_1()
            .min_w(px(320.0))
            .max_w_full()
            .child(card().w_full().child(crate::ui_layout::empty_state(
                nsh_core::t!("files_ui.cleanup_empty"),
                None,
                None,
            )))
    } else {
        nsh_core::prelude::view()
            .flex_1()
            .min_w(px(320.0))
            .max_w_full()
            .flex_col()
            .gap(px(12.0))
            .children(groups.into_iter().map(|group| group_card(pending, group)))
    };

    row()
        .w_full()
        .min_w(px(0.0))
        .flex_wrap()
        .items_start()
        .gap(px(12.0))
        .child(left)
        .child(selected_panel(state))
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Plan {
    scan_id: String,
    days: u16,
    items: Vec<Value>,
}

impl Plan {
    pub(super) fn paths(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|item| item["path"].as_str().map(str::to_owned))
            .collect()
    }
}

#[derive(PartialEq)]
pub(super) enum Operation {
    Put(Plan, u64),
    Restore(String, String),
    Purge(String, String),
    Retention(u16),
}

impl Operation {
    pub(super) fn title(&self) -> String {
        match self {
            Self::Put(..) => nsh_core::t!("system6_files_cleanup_op_put_title"),
            Self::Restore(..) => nsh_core::t!("system6_files_cleanup_op_restore_title"),
            Self::Purge(..) => nsh_core::t!("system6_files_cleanup_op_purge_title"),
            Self::Retention(_) => nsh_core::t!("system6_files_cleanup_op_retention_title"),
        }
    }

    pub(super) fn description(&self) -> String {
        match self {
            Self::Put(plan, size) => {
                let retention = if plan.days == 0 {
                    nsh_core::t!("system6_files_cleanup_put_keep")
                } else {
                    nsh_core::t!("system6_files_cleanup_put_expire", days = plan.days)
                };
                nsh_core::t!(
                    "system6_files_cleanup_put_desc",
                    count = plan.items.len(),
                    size = fmt_bytes(*size),
                    retention = retention
                )
            }
            Self::Restore(_, path) => {
                nsh_core::t!("system6_files_cleanup_restore_desc", path = path)
            }
            Self::Purge(_, path) => {
                nsh_core::t!("system6_files_cleanup_purge_desc", path = path)
            }
            Self::Retention(0) => nsh_core::t!("system6_files_cleanup_retention_off_desc"),
            Self::Retention(days) => {
                nsh_core::t!("system6_files_cleanup_retention_on_desc", days = days)
            }
        }
    }
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Inventory {
    can_write: bool,
    days: u16,
    items: Vec<BinItem>,
}

#[derive(Deserialize, PartialEq)]
struct BinItem {
    id: String,
    original: String,
    allocated: u64,
    created_at: i64,
    expires_at: Option<i64>,
    status: String,
    updated_at: i64,
    before_bytes: Option<u64>,
    after_bytes: Option<u64>,
    error: Option<String>,
}

impl BinItem {
    fn active(&self) -> bool {
        !matches!(self.status.as_str(), "restored" | "purged" | "expired")
    }

    fn label(&self) -> String {
        match self.status.as_str() {
            "stored" => nsh_core::t!("system6_files_cleanup_status_stored"),
            "restored" => nsh_core::t!("system6_files_cleanup_status_restored"),
            "purged" => nsh_core::t!("system6_files_cleanup_status_purged"),
            "expired" => nsh_core::t!("system6_files_cleanup_status_expired"),
            "failed" => nsh_core::t!("system6_files_cleanup_status_failed"),
            _ => nsh_core::t!("system6_files_cleanup_status_other"),
        }
    }

    fn tone(&self) -> Tone {
        match self.status.as_str() {
            "stored" => Tone::Success,
            "restored" | "purged" => Tone::Info,
            "expired" | "failed" => Tone::Danger,
            _ => Tone::Warning,
        }
    }
}

fn verification(before: Option<u64>, after: Option<u64>) -> String {
    let (Some(before), Some(after)) = (before, after) else {
        return nsh_core::t!("system6_files_cleanup_unmeasured");
    };
    let delta = match after.cmp(&before) {
        std::cmp::Ordering::Greater => nsh_core::t!(
            "system6_files_cleanup_delta_up",
            size = fmt_bytes(after - before)
        ),
        std::cmp::Ordering::Less => nsh_core::t!(
            "system6_files_cleanup_delta_down",
            size = fmt_bytes(before - after)
        ),
        std::cmp::Ordering::Equal => nsh_core::t!("system6_files_cleanup_delta_same"),
    };
    nsh_core::t!(
        "system6_files_cleanup_verification",
        before = fmt_bytes(before),
        after = fmt_bytes(after),
        delta = delta
    )
}

pub(super) fn review(state: Files) {
    let Some(scan_id) = state.scan.report_id() else {
        return;
    };
    if !state.start() {
        return;
    }
    let (paths, total) = state.scan.pending.with_untracked(|items| {
        (
            items.keys().cloned().collect::<Vec<_>>(),
            pending_summary(items).1,
        )
    });
    crate::spawn_root(state.owner, async move {
        let result = request::<Plan>(
            "POST",
            "quarantine/plan",
            Some(&json!({"scan_id":scan_id,"paths":paths})),
        )
        .await;
        state.busy.set(false);
        match result {
            Ok(plan)
                if plan.scan_id == scan_id
                    && plan.paths() == paths
                    && state.scan.report_id().as_deref() == Some(scan_id.as_str()) =>
            {
                state
                    .action
                    .set(Some(Rc::new(Action::Quarantine(Operation::Put(
                        plan, total,
                    )))));
            }
            Ok(_) => state.error(nsh_core::t!("system6_files_cleanup_scan_changed")),
            Err(err) => state.error(err),
        }
    });
}

async fn refresh_bin(state: &Files) {
    match request::<Inventory>("GET", "quarantine", None).await {
        Ok(items) => state.scan.bin.set(Some(Rc::new(items))),
        Err(e) => {
            state.scan.bin.set(None);
            state.error(nsh_core::t!(
                "system6_files_cleanup_bin_read_failed",
                reason = e
            ));
        }
    }
}

pub(super) fn submit(state: Files, op: &Operation, error: Signal<Option<String>>) {
    if !state.start() {
        return;
    }
    error.set(None);
    let (endpoint, body) = match op {
        Operation::Put(plan, _) => (
            "quarantine",
            json!({"confirm":true,"scan_id":plan.scan_id,"days":plan.days,"items":plan.items}),
        ),
        Operation::Restore(id, _) => ("quarantine/restore", json!({"confirm":true,"id":id})),
        Operation::Purge(id, _) => ("quarantine/purge", json!({"confirm":true,"id":id})),
        Operation::Retention(days) => ("quarantine/retention", json!({"confirm":true,"days":days})),
    };
    let message = nsh_core::t!("system6_files_cleanup_done", op = op.title());
    let changed = matches!(op, Operation::Put(..) | Operation::Restore(..));
    crate::spawn_root(state.owner, async move {
        let result = request::<Value>("POST", endpoint, Some(&body)).await;
        if changed {
            state.scan.invalidate();
            state.refresh();
        }
        match result {
            Ok(_) => {
                if let Some(items) = body["items"].as_array() {
                    state.shelf.update(|paths| {
                        paths.retain(|p| {
                            !items.iter().any(|item| {
                                item["path"].as_str().is_some_and(|old| {
                                    p == old
                                        || p.strip_prefix(old)
                                            .is_some_and(|tail| tail.starts_with('/'))
                                })
                            })
                        })
                    });
                }
                state.action.set(None);
                state.notice.set(Some((Tone::Success, message)));
            }
            Err(reason) => error.set(Some(nsh_core::t!(
                "system5_files_quarantine_failed",
                reason = reason
            ))),
        }
        refresh_bin(&state).await;
        state.busy.set(false);
    });
}

fn bin_row(state: &Files, item: &BinItem, can_write: bool) -> View {
    use crate::hub_ui::{muted_text, paragraph, stamp};
    let status_label = item.label();
    let status_tone = item.tone();
    let mut line = row()
        .w_full()
        .flex_wrap()
        .child(status_badge(status_label, move || status_tone))
        .child(hint(fmt_bytes(item.allocated)));
    if can_write && item.active() {
        let action = state.action;
        let busy = state.busy;
        let restore = (item.id.clone(), item.original.clone());
        let purge = restore.clone();
        line = line
            .child(button_secondary_state(
                nsh_core::t!("system6_files_cleanup_restore"),
                move || busy.get(),
                move || {
                    action.set(Some(Rc::new(Action::Quarantine(Operation::Restore(
                        restore.0.clone(),
                        restore.1.clone(),
                    )))));
                },
            ))
            .child(button_danger_outline(
                nsh_core::t!("system6_files_cleanup_purge"),
                move || busy.get(),
                move || {
                    action.set(Some(Rc::new(Action::Quarantine(Operation::Purge(
                        purge.0.clone(),
                        purge.1.clone(),
                    )))));
                },
            ));
    }
    let timing = if item.status == "stored" {
        item.expires_at.map_or_else(
            || nsh_core::t!("system6_files_cleanup_manual_keep"),
            |t| nsh_core::t!("system6_files_cleanup_expires_at", time = stamp(t)),
        )
    } else {
        nsh_core::t!(
            "system6_files_cleanup_updated_at",
            time = stamp(item.updated_at)
        )
    };
    let mut entry = nsh_core::prelude::view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(line)
        .child(paragraph(item.original.clone()))
        .child(muted_text(nsh_core::t!(
            "system6_files_cleanup_moved_at",
            time = stamp(item.created_at),
            timing = timing
        )))
        .child(muted_text(verification(
            item.before_bytes,
            item.after_bytes,
        )));
    if let Some(error) = &item.error {
        entry = entry.child(inline_alert(error.clone(), || Tone::Danger));
    }
    entry
}

fn inventory(state: Files, list: Rc<Inventory>) -> View {
    let active = list.items.iter().filter(|i| i.active()).count();
    let mut panel = nsh_core::prelude::view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(hint(nsh_core::t!(
            "system6_files_cleanup_inventory_summary",
            active = active
        )));
    if list.can_write {
        let input = signal(list.days.to_string());
        let action = state.action;
        let busy = state.busy;
        let current = list.days;
        panel = panel.child(
            row()
                .w_full()
                .flex_wrap()
                .child(hint(nsh_core::t!("system6_files_cleanup_retention_hint")))
                .child(nsh_core::prelude::view().w(px(88.0)).child(text_field(
                    nsh_core::t!("system6_files_cleanup_days"),
                    input,
                    move |v| input.set(v),
                )))
                .child(button_secondary_state(
                    nsh_core::t!("system6_files_cleanup_change_retention"),
                    move || {
                        busy.get()
                            || input
                                .with(|s| !s.parse::<u16>().is_ok_and(|v| v <= 365 && v != current))
                    },
                    move || {
                        if let Ok(days) = input.get_untracked().parse::<u16>() {
                            action.set(Some(Rc::new(Action::Quarantine(Operation::Retention(
                                days,
                            )))));
                        }
                    },
                )),
        );
    }
    if list.items.is_empty() {
        return panel.child(crate::ui_layout::empty_state(
            nsh_core::t!("system3_files_quarantine_title"),
            Some(nsh_core::t!("system3_files_quarantine_empty").to_string()),
            None,
        ));
    }
    panel.child(
        scroll().w_full().min_w(px(0.0)).max_h(px(440.0)).child(
            nsh_core::prelude::view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .children(
                    list.items
                        .iter()
                        .map(|item| bin_row(&state, item, list.can_write)),
                ),
        ),
    )
}

pub(super) fn quarantine_panel(state: Files) -> View {
    let bin = state.scan.bin;
    let busy = state.busy;
    let loader = state.clone();
    card()
        .w_full()
        .min_w(px(0.0))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .child(heading(nsh_core::t!("system6_files_cleanup_bin_title")))
                .child(hint(nsh_core::t!("system6_files_cleanup_bin_hint")))
                .child(button_secondary_state(
                    move || {
                        if bin.with(Option::is_some) {
                            nsh_core::t!("system6_files_cleanup_refresh_bin")
                        } else {
                            nsh_core::t!("system6_files_cleanup_open_bin")
                        }
                    },
                    move || busy.get(),
                    move || {
                        let state = loader.clone();
                        if state.start() {
                            crate::spawn_root(state.owner, async move {
                                refresh_bin(&state).await;
                                state.busy.set(false);
                            });
                        }
                    },
                ))
                .child(when(
                    move || bin.with(Option::is_some),
                    move || {
                        small_button(nsh_core::t!("system6_files_cleanup_collapse"), move || {
                            bin.set(None)
                        })
                    },
                )),
        )
        .child(dynamic(move || {
            bin.get().map(|list| inventory(state.clone(), list))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_group(items: Vec<(&str, u64)>) -> CleanupGroup {
        let total = items.iter().map(|(_, s)| *s).sum();
        let count = items.len();
        CleanupGroup {
            id: "build".to_string(),
            total_allocated: total,
            total_apparent: total,
            item_count: count,
            items: items
                .into_iter()
                .map(|(path, allocated)| CleanupItem {
                    path: path.to_string(),
                    name: path.rsplit('/').next().unwrap_or(path).to_string(),
                    allocated,
                    apparent: allocated,
                    files: 1,
                    is_dir: true,
                    reason: "构建输出目录".to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn cleanup_group_deserializes_fields_and_defaults() {
        let minimal: CleanupGroup = serde_json::from_value(json!({
            "id": "cache",
            "total_allocated": 4096,
            "total_apparent": 2048,
            "item_count": 0
        }))
        .expect("deserialize minimal cleanup group");
        assert_eq!(minimal.id, "cache");
        assert!(minimal.items.is_empty());

        let full: CleanupGroup = serde_json::from_value(json!({
            "id": "build",
            "total_allocated": 8192,
            "total_apparent": 6000,
            "item_count": 1,
            "items": [{
                "path": "/app/node_modules",
                "name": "node_modules",
                "allocated": 8192,
                "apparent": 6000,
                "files": 42,
                "is_dir": true,
                "reason": "Node.js 依赖目录"
            }]
        }))
        .expect("deserialize full cleanup group");
        assert_eq!(full.items.len(), 1);
        assert_eq!(full.items[0].files, 42);
        assert!(full.items[0].is_dir);
        assert_eq!(full.items[0].reason, "Node.js 依赖目录");
    }

    #[test]
    fn group_toggle_selects_and_unselects_preserving_other_items() {
        let group = sample_group(vec![("/a/dist", 100), ("/b/target", 200)]);
        let mut pending = BTreeMap::new();
        pending.insert("/other.log".to_string(), 50);

        assert!(!is_group_all_selected(&group, &pending));
        toggle_group_selection(&group, &mut pending);
        assert!(is_group_all_selected(&group, &pending));
        assert_eq!(pending.get("/a/dist"), Some(&100));
        assert_eq!(pending.get("/b/target"), Some(&200));
        assert_eq!(pending.get("/other.log"), Some(&50));

        toggle_group_selection(&group, &mut pending);
        assert!(!is_group_all_selected(&group, &pending));
        assert!(!pending.contains_key("/a/dist"));
        assert!(!pending.contains_key("/b/target"));
        assert_eq!(pending.get("/other.log"), Some(&50));
    }

    #[test]
    fn pending_summary_counts_and_saturates() {
        let mut pending = BTreeMap::new();
        assert_eq!(pending_summary(&pending), (0, 0));

        pending.insert("/a".to_string(), u64::MAX - 5);
        pending.insert("/b".to_string(), 100);
        assert_eq!(pending_summary(&pending), (2, u64::MAX));
    }

    #[test]
    fn verification_does_not_claim_estimated_savings() {
        crate::hub_ui::test_locale::run(|| {
            assert!(verification(Some(1024), Some(1024)).contains("无变化"));
            assert!(verification(Some(1024), Some(512)).contains("减少"));
            assert!(verification(Some(0), Some(512)).contains("增加"));
            assert!(verification(Some(1024), None).contains("未能"));
        });
    }

    #[test]
    fn group_label_covers_all_categories() {
        crate::with_page_owner(|| {
            for id in ["cache", "build", "toolchain", "code", "media"] {
                let label = group_label(id);
                assert!(!label.is_empty());
                assert_ne!(label, id, "missing i18n label for {id}");
            }
            assert_eq!(group_label("unknown"), "unknown");
        });
    }
}
