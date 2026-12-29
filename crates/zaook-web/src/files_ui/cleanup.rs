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
                                            nsh_core::prelude::view()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(999.0))
                                                .bg(move || theme().muted)
                                                .child(
                                                    text(reason).text_size(px(10.5)).text_color(
                                                        move || theme().muted_foreground,
                                                    ),
                                                )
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
    let action = state.action;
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
                    move || {
                        let items = pending
                            .with_untracked(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect());
                        action.set(Some(Rc::new(Action::Review(items))));
                    },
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
            .child(
                card()
                    .w_full()
                    .child(hint(nsh_core::t!("files_ui.cleanup_empty"))),
            )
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
