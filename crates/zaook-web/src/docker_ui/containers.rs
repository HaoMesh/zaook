//! Docker 容器列表：按 Compose 项目聚合的操作条 + 原生数据表，单容器动作与日志入口。

use std::collections::BTreeMap;
use std::rc::Rc;

use nsh_base::{DataTableCell, DataTableColumn, DataTableRows, data_table, theme};
use nsh_core::{prelude::*, t};

use super::*;
use crate::ui::{Tone, card, status_badge};
use crate::ui_layout::toolbar;

const TABLE_HEIGHT: f32 = 420.0;
const TABLE_ROW_HEIGHT: f32 = 36.0;
const TABLE_HEADER_HEIGHT: f32 = 30.0;

const COL_STATE: f32 = 96.0;
const COL_NAME: f32 = 240.0;
const COL_IMAGE: f32 = 200.0;
const COL_PORTS: f32 = 150.0;
const COL_PROJECT: f32 = 130.0;
const COL_STATUS: f32 = 170.0;
const COL_ACTIONS: f32 = 330.0;

/// 容器状态筛选（原生 `toggle_group()`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContainerFilter {
    All,
    Running,
    Paused,
    Stopped,
}

impl ContainerFilter {
    fn accepts(self, state: &str) -> bool {
        let state = state.trim().to_ascii_lowercase();
        match self {
            Self::All => true,
            Self::Running => state == "running",
            Self::Paused => matches!(state.as_str(), "paused" | "restarting"),
            Self::Stopped => matches!(state.as_str(), "exited" | "dead" | "created"),
        }
    }
}

pub(super) fn state_tone(state: &str) -> Tone {
    match state.trim().to_ascii_lowercase().as_str() {
        "running" => Tone::Success,
        "paused" | "restarting" => Tone::Warning,
        "created" => Tone::Info,
        "exited" | "dead" | "removing" => Tone::Danger,
        _ => Tone::Muted,
    }
}

pub(super) fn state_label(state: &str) -> String {
    match state.trim().to_ascii_lowercase().as_str() {
        "running" => t!("docker_ui.state_running"),
        "paused" => t!("docker_ui.state_paused"),
        "exited" => t!("docker_ui.state_exited"),
        "created" => t!("docker_ui.state_created"),
        "restarting" => t!("docker_ui.state_restarting"),
        "dead" => t!("docker_ui.state_dead"),
        other if !other.is_empty() => other.to_owned(),
        _ => t!("common.unknown"),
    }
}

pub(super) fn group_tone(running: usize, total: usize) -> Tone {
    if total == 0 {
        Tone::Muted
    } else if running == 0 {
        Tone::Danger
    } else if running == total {
        Tone::Success
    } else {
        Tone::Warning
    }
}

pub(super) fn group_status_label(running: usize, total: usize) -> String {
    if total == 0 || running == 0 {
        t!("docker_ui.compose_status_stopped")
    } else if running == total {
        t!("docker_ui.compose_status_running")
    } else {
        t!("docker_ui.compose_status_partial")
    }
}

/// 单容器动作列：按容器状态给出启停、日志、终端与删除。
fn row_actions(state: DockerState, c: ContainerView) -> View {
    let busy = state.busy;
    let mut actions = view().flex_row().items_center().flex_wrap().gap(px(4.0));

    match c.state.trim().to_ascii_lowercase().as_str() {
        "running" => {
            for action in [Disruption::Stop, Disruption::Restart, Disruption::Pause] {
                let st = state.clone();
                let id = c.id.clone();
                let name = c.name.clone();
                actions = actions.child(small_danger_btn(
                    action.label(),
                    move || busy.get(),
                    move || {
                        st.open_confirm(ConfirmModal::ContainerDisruption {
                            id: id.clone(),
                            name: name.clone(),
                            action: action.clone(),
                        });
                    },
                ));
            }
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();
            let id_term = c.id.clone();
            actions = actions
                .child(small_btn(
                    t!("docker_ui.btn_logs"),
                    || false,
                    move || {
                        st_logs.open_logs(id_logs.clone(), sid_logs.clone(), name_logs.clone());
                    },
                ))
                .child(small_btn(
                    t!("docker_ui.btn_terminal"),
                    move || busy.get(),
                    move || crate::terminal_ui::open_container_session(id_term.clone()),
                ));
        }
        "paused" => {
            let st_unpause = state.clone();
            let id_unpause = c.id.clone();
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();
            actions = actions
                .child(small_btn(
                    t!("docker_ui.btn_unpause"),
                    move || busy.get(),
                    move || st_unpause.run_container_action(id_unpause.clone(), "unpause"),
                ))
                .child(small_btn(
                    t!("docker_ui.btn_logs"),
                    || false,
                    move || {
                        st_logs.open_logs(id_logs.clone(), sid_logs.clone(), name_logs.clone());
                    },
                ));
        }
        _ => {
            let st_start = state.clone();
            let id_start = c.id.clone();
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();
            actions = actions
                .child(small_btn(
                    t!("docker_ui.btn_start"),
                    move || busy.get(),
                    move || st_start.run_container_action(id_start.clone(), "start"),
                ))
                .child(small_btn(
                    t!("docker_ui.btn_logs"),
                    || false,
                    move || {
                        st_logs.open_logs(id_logs.clone(), sid_logs.clone(), name_logs.clone());
                    },
                ));
        }
    }

    let st_rm = state.clone();
    let id_rm = c.id.clone();
    let name_rm = c.name.clone();
    actions.child(small_danger_btn(
        t!("docker_ui.btn_remove"),
        move || busy.get(),
        move || {
            st_rm.open_confirm(ConfirmModal::ContainerRemove {
                id: id_rm.clone(),
                name: name_rm.clone(),
            });
        },
    ))
}

fn container_columns(state: DockerState, rows: Rc<Vec<ContainerView>>) -> Vec<DataTableColumn> {
    let mut state_col = dt_column("state", t!("docker_ui.col_state"), COL_STATE);
    state_col.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        move |cell: &DataTableCell| {
            let (label, tone) = rows
                .get(cell.row as usize)
                .map(|c| (state_label(&c.state), state_tone(&c.state)))
                .unwrap_or_else(|| (cell.text.to_string(), Tone::Muted));
            status_badge(label, move || tone).into_element()
        }
    }));

    let mut name_col = dt_column("name", t!("docker_ui.col_name"), COL_NAME);
    name_col.grow = Some(1.0);
    name_col.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        let state = state.clone();
        move |cell: &DataTableCell| {
            let Some(c) = rows.get(cell.row as usize).cloned() else {
                return view().into_element();
            };
            let label = c.name.clone();
            let tip = if c.created_at.trim().is_empty() {
                c.id.clone()
            } else {
                format!("{}\n{}", c.id, c.created_at)
            };
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(label.clone())
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(label)),
                )
                .child(
                    text(c.short_id.clone())
                        .flex_none()
                        .text_size(px(11.0))
                        .font_family(mono_font)
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(tip)),
                )
                .child(state.copy_resource(t!("system5_copy_id"), c.id))
                .into_element()
        }
    }));

    let image_col = dt_column("image", t!("docker_ui.col_image"), COL_IMAGE);
    let ports_col = dt_column("ports", t!("docker_ui.col_ports"), COL_PORTS);
    let status_col = dt_column("status", t!("docker_ui.col_status"), COL_STATUS);

    let mut project_col = dt_column("project", t!("docker_ui.col_project"), COL_PROJECT);
    project_col.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        move |cell: &DataTableCell| {
            let c = rows.get(cell.row as usize);
            let label = c
                .map(|c| c.project.clone().unwrap_or_default())
                .unwrap_or_else(|| cell.text.to_string());
            if label.trim().is_empty() {
                return text(t!("docker_ui.group_standalone"))
                    .max_w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            let files = c.map(|c| c.config_files.clone()).unwrap_or_default();
            let mut node = text(label.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .tooltip(text_tooltip(label));
            if !files.is_empty() {
                node = node.tooltip(text_tooltip(t!(
                    "docker_ui.group_config_files",
                    files = files.join(", ")
                )));
            }
            node.into_element()
        }
    }));

    let mut actions = dt_column("actions", t!("docker_ui.col_actions"), COL_ACTIONS);
    actions.selectable = Some(false);
    actions.resizable = Some(false);
    actions.movable = Some(false);
    actions.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        let state = state.clone();
        move |cell: &DataTableCell| match rows.get(cell.row as usize).cloned() {
            Some(c) => row_actions(state.clone(), c).into_element(),
            None => view().into_element(),
        }
    }));

    vec![
        state_col,
        name_col,
        image_col,
        ports_col,
        project_col,
        status_col,
        actions,
    ]
}

/// Compose 项目操作条：保留组级启动 / 停止 / 重启 / 下线与分组计数。
fn project_actions(state: DockerState, rows: &[ContainerView]) -> View {
    let busy = state.busy;
    let mut order: Vec<String> = Vec::new();
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for c in rows {
        let Some(project) = c
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            continue;
        };
        if !counts.contains_key(project) {
            order.push(project.to_owned());
        }
        let entry = counts.entry(project.to_owned()).or_insert((0, 0));
        entry.1 += 1;
        if c.state.eq_ignore_ascii_case("running") {
            entry.0 += 1;
        }
    }

    let mut col = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
    for project in order {
        let (running, total) = counts.get(&project).copied().unwrap_or((0, 0));
        let tone = group_tone(running, total);
        let badge = group_status_label(running, total);
        let st_up = state.clone();
        let p_up = project.clone();
        let st_stop = state.clone();
        let p_stop = project.clone();
        let st_restart = state.clone();
        let p_restart = project.clone();
        let st_down = state.clone();
        let p_down = project.clone();
        col = col.child(
            card().w_full().px(px(12.0)).py(px(10.0)).child(toolbar(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(
                        text(project.clone())
                            .max_w_full()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground)
                            .tooltip(text_tooltip(project.clone())),
                    )
                    .child(status_badge(badge, move || tone))
                    .child(
                        text(t!(
                            "docker_ui.group_count",
                            running = running,
                            total = total
                        ))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                    ),
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(small_btn(
                        t!("docker_ui.btn_start"),
                        move || busy.get(),
                        move || {
                            st_up.run_compose_action(p_up.clone(), "up", false);
                        },
                    ))
                    .child(small_btn(
                        t!("docker_ui.btn_stop"),
                        move || busy.get(),
                        move || {
                            st_stop.run_compose_action(p_stop.clone(), "stop", false);
                        },
                    ))
                    .child(small_btn(
                        t!("docker_ui.btn_restart"),
                        move || busy.get(),
                        move || {
                            st_restart.run_compose_action(p_restart.clone(), "restart", false);
                        },
                    ))
                    .child(small_danger_btn(
                        t!("docker_ui.btn_down"),
                        move || busy.get(),
                        move || {
                            st_down.open_confirm(ConfirmModal::ComposeDown {
                                project: p_down.clone(),
                            });
                        },
                    )),
            )),
        );
    }
    col
}

pub(super) fn tab_view(state: DockerState) -> View {
    let containers = state.containers;
    let loaded = state.containers_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let filter = state.container_filter;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(toolbar(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(filter_group(
                    state.container_filter,
                    t!("docker_ui.container_filter_label"),
                    vec![
                        (ContainerFilter::All, t!("docker_ui.filter_all")),
                        (ContainerFilter::Running, t!("docker_ui.state_running")),
                        (ContainerFilter::Paused, t!("docker_ui.state_paused")),
                        (ContainerFilter::Stopped, t!("docker_ui.state_exited")),
                    ],
                ))
                .child(status_badge(
                    move || {
                        let (running, total) = containers.with(|list| {
                            (
                                list.iter()
                                    .filter(|c| c.state.eq_ignore_ascii_case("running"))
                                    .count(),
                                list.len(),
                            )
                        });
                        t!(
                            "docker_ui.stat_containers",
                            running = running,
                            total = total
                        )
                    },
                    move || {
                        let (running, total) = containers.with(|list| {
                            (
                                list.iter()
                                    .filter(|c| c.state.eq_ignore_ascii_case("running"))
                                    .count(),
                                list.len(),
                            )
                        });
                        if total == 0 || running == 0 {
                            Tone::Muted
                        } else if running == total {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                )),
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("docker_ui.refreshing")
                        } else {
                            t!("docker_ui.refresh")
                        }
                    },
                    move || loading.get() || busy.get(),
                    move || st_refresh.load_tab(DockerTab::Containers, false),
                ))
                .child(small_danger_btn(
                    t!("docker_ui.btn_prune_containers"),
                    move || busy.get(),
                    move || st_prune.open_confirm(ConfirmModal::PruneContainers),
                )),
        ))
        .child(dynamic(move || {
            let list = containers.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st_empty = st_list.clone();
                return view()
                    .w_full()
                    .child(crate::ui_layout::empty_state(
                        t!("docker_ui.containers_empty"),
                        Some(t!("system3_docker_containers_empty").to_string()),
                        Some(
                            button_secondary_state(
                                t!("docker_ui.refresh"),
                                move || loading.get() || busy.get(),
                                move || st_empty.load_tab(DockerTab::Containers, false),
                            )
                            .into_element(),
                        ),
                    ))
                    .into_element();
            }

            let rows: Vec<ContainerView> = list
                .into_iter()
                .filter(|c| filter.get().accepts(&c.state))
                .collect();
            if rows.is_empty() {
                let st_clear = st_list.clone();
                return view()
                    .w_full()
                    .child(crate::ui_layout::empty_state(
                        t!("docker_ui.containers_filter_empty"),
                        None,
                        Some(
                            button_secondary_state(
                                t!("docker_ui.filter_all"),
                                || false,
                                move || st_clear.container_filter.set(ContainerFilter::All),
                            )
                            .into_element(),
                        ),
                    ))
                    .into_element();
            }

            let rows = Rc::new(rows);
            let data = DataTableRows::new(rows.len())
                .texts("state", rows.iter().map(|c| c.state.clone()))
                .texts("name", rows.iter().map(|c| c.name.clone()))
                .texts("image", rows.iter().map(|c| c.image.clone()))
                .texts("ports", rows.iter().map(|c| c.ports.clone()))
                .texts(
                    "project",
                    rows.iter().map(|c| c.project.clone().unwrap_or_default()),
                )
                .texts("status", rows.iter().map(|c| c.status.clone()));
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(project_actions(st_list.clone(), rows.as_slice()))
                .child(
                    data_table()
                        .w_full()
                        .h(px(TABLE_HEIGHT))
                        .row_height(px(TABLE_ROW_HEIGHT))
                        .header_height(px(TABLE_HEADER_HEIGHT))
                        .columns(container_columns(st_list.clone(), rows.clone()))
                        .data(data)
                        .row_selectable(false)
                        .column_selectable(false)
                        .row_header(false)
                        .resizable_columns(false)
                        .movable_columns(false)
                        .styles(dt_styles())
                        .accessibility_label(t!("docker_ui.containers_table_label"))
                        .into_element(),
                )
                .into_element()
        }))
}
