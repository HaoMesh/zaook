//! Docker 容器列表：按 Compose 项目分组，支持折叠、组级 Compose 操作与单容器动作。

use std::collections::{BTreeMap, BTreeSet};

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};

use super::*;
use crate::ui::{Tone, card, status_badge};

fn state_tone(state: &str) -> Tone {
    match state.trim().to_ascii_lowercase().as_str() {
        "running" => Tone::Success,
        "paused" | "restarting" => Tone::Warning,
        "created" => Tone::Info,
        "exited" | "dead" | "removing" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn state_label(state: &str) -> String {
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

fn group_tone(running: usize, total: usize) -> Tone {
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

fn group_status_label(running: usize, total: usize) -> String {
    if total == 0 || running == 0 {
        t!("docker_ui.compose_status_stopped")
    } else if running == total {
        t!("docker_ui.compose_status_running")
    } else {
        t!("docker_ui.compose_status_partial")
    }
}

fn container_row(state: DockerState, c: ContainerView) -> View {
    let busy = state.busy;
    let st_lower = c.state.trim().to_ascii_lowercase();
    let tone = state_tone(&st_lower);
    let badge = state_label(&st_lower);

    let image_label = t!("docker_ui.container_image", image = c.image.clone());
    let mut meta = view()
        .w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(12.0))
        .child(
            text(image_label.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
                .tooltip(text_tooltip(image_label)),
        );
    if !c.ports.trim().is_empty() {
        let ports_label = t!("docker_ui.container_ports", ports = c.ports.clone());
        meta = meta.child(
            text(ports_label.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .font_family(mono_font)
                .text_color(move || theme().muted_foreground)
                .tooltip(text_tooltip(ports_label)),
        );
    }
    if !c.status.trim().is_empty() {
        meta = meta.child(
            text(c.status.clone())
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground)
                .tooltip(text_tooltip(c.status.clone())),
        );
    }

    let mut actions = view().flex_row().items_center().flex_wrap().gap(px(6.0));

    match st_lower.as_str() {
        "running" => {
            let disrupt = |action: Disruption| {
                let st = state.clone();
                let id = c.id.clone();
                let name = c.name.clone();
                small_danger_btn(
                    action.label(),
                    move || busy.get(),
                    move || {
                        st.open_confirm(ConfirmModal::ContainerDisruption {
                            id: id.clone(),
                            name: name.clone(),
                            action: action.clone(),
                        });
                    },
                )
            };
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();
            let id_term = c.id.clone();

            actions = actions
                .child(disrupt(Disruption::Stop))
                .child(disrupt(Disruption::Restart))
                .child(disrupt(Disruption::Pause))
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
            let st1 = state.clone();
            let id1 = c.id.clone();
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();

            actions = actions
                .child(small_btn(
                    t!("docker_ui.btn_unpause"),
                    move || busy.get(),
                    move || st1.run_container_action(id1.clone(), "unpause"),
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
            let st1 = state.clone();
            let id1 = c.id.clone();
            let st_logs = state.clone();
            let id_logs = c.id.clone();
            let sid_logs = c.short_id.clone();
            let name_logs = c.name.clone();

            actions = actions
                .child(small_btn(
                    t!("docker_ui.btn_start"),
                    move || busy.get(),
                    move || st1.run_container_action(id1.clone(), "start"),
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
    actions = actions.child(small_danger_btn(
        t!("docker_ui.btn_remove"),
        move || busy.get(),
        move || {
            st_rm.open_confirm(ConfirmModal::ContainerRemove {
                id: id_rm.clone(),
                name: name_rm.clone(),
            });
        },
    ));

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(move || theme().border)
        .child(
            view()
                .flex_1()
                .min_w(px(200.0))
                .max_w_full()
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(status_badge(badge, move || tone))
                        .child(
                            text(c.name.clone())
                                .tooltip(text_tooltip(c.name))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .max_w_full()
                                .truncate()
                                .text_color(move || theme().foreground),
                        )
                        .child(crate::ui_layout::info_hover(
                            text(c.short_id)
                                .text_size(px(12.0))
                                .font_family(mono_font)
                                .text_color(move || theme().muted_foreground),
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    text(t!("docker_ui.container_image", image = c.image))
                                        .text_size(px(12.0))
                                        .text_color(move || theme().foreground),
                                )
                                .child(
                                    text(c.id.clone())
                                        .w_full()
                                        .text_size(px(11.0))
                                        .font_family(mono_font)
                                        .text_color(move || theme().muted_foreground),
                                )
                                .when(!c.created_at.is_empty(), |v| {
                                    v.child(
                                        text(c.created_at)
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                }),
                        ))
                        .child(state.copy_resource(t!("system5_copy_id"), c.id)),
                )
                .child(meta),
        )
        .child(actions)
}

fn group_card(
    state: DockerState,
    group_key: String,
    title: String,
    project_name: Option<String>,
    items: Vec<ContainerView>,
) -> View {
    let busy = state.busy;
    let collapsed_sig = state.collapsed_groups;
    let total = items.len();
    let running = items
        .iter()
        .filter(|c| c.state.eq_ignore_ascii_case("running"))
        .count();
    let tone = group_tone(running, total);
    let badge = group_status_label(running, total);

    let mut cfg_set: BTreeSet<String> = BTreeSet::new();
    for c in &items {
        for f in &c.config_files {
            if !f.trim().is_empty() {
                cfg_set.insert(f.clone());
            }
        }
    }
    let cfg_line = if cfg_set.is_empty() {
        None
    } else {
        Some(cfg_set.into_iter().collect::<Vec<_>>().join(", "))
    };

    let key_toggle = group_key.clone();
    let key_arrow = group_key.clone();
    let key_body = group_key;

    let mut header_row = view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.0))
        .child(
            button()
                .max_w_full()
                .overflow_hidden()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .hover(move |s| s.bg(move || theme().accent))
                .on_press(move || {
                    collapsed_sig.update(|set| {
                        if !set.remove(&key_toggle) {
                            set.insert(key_toggle.clone());
                        }
                    });
                })
                .child(
                    text(move || {
                        if collapsed_sig.with(|s| s.contains(&key_arrow)) {
                            "▸"
                        } else {
                            "▾"
                        }
                    })
                    .text_size(px(13.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(title.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground)
                        .tooltip(text_tooltip(title)),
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
        );

    if let Some(proj) = project_name {
        let st_up = state.clone();
        let p_up = proj.clone();
        let st_stop = state.clone();
        let p_stop = proj.clone();
        let st_restart = state.clone();
        let p_restart = proj.clone();
        let st_down = state.clone();
        let p_down = proj;

        header_row = header_row.child(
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
                    move || st_restart.run_compose_action(p_restart.clone(), "restart", false),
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
        );
    }

    let mut body = card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(16.0))
        .py(px(14.0))
        .gap(px(6.0))
        .child(header_row);
    if let Some(files) = cfg_line {
        let files_label = t!("docker_ui.group_config_files", files = files);
        body = body.child(
            text(files_label.clone())
                .text_size(px(11.0))
                .font_family(mono_font)
                .max_w_full()
                .truncate()
                .text_color(move || theme().muted_foreground)
                .tooltip(text_tooltip(files_label)),
        );
    }

    let rows_state = state.clone();
    body.child(when(
        move || !collapsed_sig.with(|s| s.contains(&key_body)),
        move || {
            let mut col = view().w_full().flex_col();
            for item in items.iter().cloned() {
                col = col.child(container_row(rows_state.clone(), item));
            }
            col
        },
    ))
}

pub(super) fn tab_view(state: DockerState) -> View {
    let containers = state.containers;
    let loaded = state.containers_loaded;
    let loading = state.tab_loading;
    let st = state.clone();

    view()
        .w_full()
        .flex_col()
        .gap(px(12.0))
        .child(dynamic(move || {
            let list = containers.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st_empty = st.clone();
                let busy = state.busy;
                return view()
                    .w_full()
                    .child(crate::ui_layout::empty_state(
                        t!("docker_ui.containers_empty"),
                        Some(t!("system3_docker_containers_empty").to_string()),
                        Some(
                            crate::ui::button_secondary_state(
                                t!("docker_ui.refresh"),
                                move || loading.get() || busy.get(),
                                move || st_empty.load_tab(DockerTab::Containers, false),
                            )
                            .into_element(),
                        ),
                    ))
                    .into_element();
            }

            let mut grouped: BTreeMap<String, Vec<ContainerView>> = BTreeMap::new();
            let mut standalone: Vec<ContainerView> = Vec::new();
            for c in list {
                match c.project.as_deref().map(str::trim) {
                    Some(proj) if !proj.is_empty() => {
                        grouped.entry(proj.to_owned()).or_default().push(c);
                    }
                    _ => standalone.push(c),
                }
            }

            let mut col = view().w_full().flex_col().gap(px(12.0));
            for (proj, items) in grouped {
                col = col.child(group_card(
                    st.clone(),
                    format!("project:{proj}"),
                    proj.clone(),
                    Some(proj),
                    items,
                ));
            }
            if !standalone.is_empty() {
                col = col.child(group_card(
                    st.clone(),
                    "__standalone__".to_owned(),
                    t!("docker_ui.group_standalone"),
                    None,
                    standalone,
                ));
            }
            col.into_element()
        }))
}
