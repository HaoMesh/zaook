//! Docker 总览（只读汇总）、运行环境设置与未接入模块的明确空态。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::{prelude::*, t};

use super::*;
use crate::ui::{Tone, button_secondary_state, card, inline_alert, kv_row, status_badge, tone_fg};
use crate::ui_layout::{
    empty_state, loading_state, table_head, table_panel, table_row, td, td_muted, th,
};

fn stat_card(label: String, value: impl IntoReactive<SharedString> + 'static, tone: Tone) -> View {
    card()
        .min_w(px(136.0))
        .flex_1()
        .flex_col()
        .gap(px(6.0))
        .child(
            text(label)
                .text_size(px(11.5))
                .text_color(move || theme().muted_foreground),
        )
        .child(status_badge(value, move || tone))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiskKind {
    Images,
    Containers,
    Volumes,
    BuildCache,
}

impl DiskKind {
    fn parse(kind: &str) -> Option<Self> {
        let kind = kind.trim().to_ascii_lowercase();
        if kind.contains("image") {
            Some(Self::Images)
        } else if kind.contains("container") {
            Some(Self::Containers)
        } else if kind.contains("volume") {
            Some(Self::Volumes)
        } else if kind.contains("cache") || kind.contains("build") {
            Some(Self::BuildCache)
        } else {
            None
        }
    }

    fn label(self) -> String {
        match self {
            Self::Images => t!("docker_ui.disk_type_images"),
            Self::Containers => t!("docker_ui.disk_type_containers"),
            Self::Volumes => t!("docker_ui.disk_type_volumes"),
            Self::BuildCache => t!("docker_ui.disk_type_build_cache"),
        }
    }

    fn action(self) -> ConfirmModal {
        match self {
            Self::Images => ConfirmModal::PruneImages,
            Self::Containers => ConfirmModal::PruneContainers,
            Self::Volumes => ConfirmModal::PruneVolumes,
            Self::BuildCache => ConfirmModal::PruneBuildCache,
        }
    }

    fn action_label(self) -> String {
        match self {
            Self::Images => t!("docker_ui.btn_prune_images"),
            Self::Containers => t!("docker_ui.btn_prune_containers"),
            Self::Volumes => t!("docker_ui.btn_prune_volumes"),
            Self::BuildCache => t!("docker_ui.btn_prune_build_cache"),
        }
    }
}

pub(super) fn prune_options_bar(state: DockerState) -> View {
    let st_all = state.clone();
    let st_any = state.clone();
    let st_24 = state.clone();
    let st_72 = state.clone();
    let st_168 = state.clone();
    let st_720 = state.clone();
    let all = state.prune_all;
    let until = state.prune_until;
    view()
        .w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(8.0))
        .child(button_secondary_state(
            move || {
                if all.get() {
                    t!("docker_ui.prune_all_on")
                } else {
                    t!("docker_ui.prune_all_off")
                }
            },
            || false,
            move || st_all.set_prune_all(!all.get_untracked()),
        ))
        .child(small_btn(
            t!("docker_ui.prune_until_any"),
            move || until.get() == "",
            move || st_any.set_prune_until(""),
        ))
        .child(small_btn(
            "24h",
            move || until.get() == "24h",
            move || st_24.set_prune_until("24h"),
        ))
        .child(small_btn(
            "72h",
            move || until.get() == "72h",
            move || st_72.set_prune_until("72h"),
        ))
        .child(small_btn(
            "168h",
            move || until.get() == "168h",
            move || st_168.set_prune_until("168h"),
        ))
        .child(small_btn(
            "720h",
            move || until.get() == "720h",
            move || st_720.set_prune_until("720h"),
        ))
}

fn disk_usage_header() -> View {
    table_head()
        .child(
            view()
                .flex_1()
                .min_w(px(120.0))
                .child(th(t!("docker_ui.disk_col_type"))),
        )
        .child(
            view()
                .w(px(120.0))
                .flex_none()
                .child(th(t!("docker_ui.disk_col_count"))),
        )
        .child(
            view()
                .w(px(120.0))
                .flex_none()
                .child(th(t!("docker_ui.disk_col_size"))),
        )
        .child(
            view()
                .w(px(140.0))
                .flex_none()
                .child(th(t!("docker_ui.disk_col_reclaimable"))),
        )
        .child(
            view()
                .w(px(170.0))
                .flex_none()
                .child(th(t!("docker_ui.col_actions"))),
        )
}

fn disk_usage_row(state: DockerState, item: DiskUsageItem) -> View {
    let kind = DiskKind::parse(&item.kind);
    let type_label = kind.map(DiskKind::label).unwrap_or(item.kind);
    let count = format!("{} / {}", item.total_count, item.active);
    let size = if item.size.trim().is_empty() {
        t!("common.unknown")
    } else {
        item.size
    };
    let reclaimable = item.reclaimable;
    let reclaimable_missing = reclaimable.trim().is_empty();
    let reclaimable_text = if reclaimable_missing {
        "—".to_string()
    } else {
        reclaimable
    };
    let reclaimable_empty = reclaimable_missing || reclaimable_text.trim() == "0B";

    let mut action_cell = view().w(px(170.0)).flex_none().flex_row().items_center();
    if let Some(kind) = kind {
        let st_action = state.clone();
        let busy = state.busy;
        action_cell = action_cell.child(small_danger_btn(
            kind.action_label(),
            move || busy.get(),
            move || st_action.open_confirm(kind.action()),
        ));
    }

    table_row()
        .child(
            view()
                .flex_1()
                .min_w(px(120.0))
                .child(td(type_label)),
        )
        .child(view().w(px(120.0)).flex_none().child(td_muted(count)))
        .child(view().w(px(120.0)).flex_none().child(td_muted(size)))
        .child(
            view()
                .w(px(140.0))
                .flex_none()
                .child(
                    text(reclaimable_text)
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if reclaimable_empty {
                                theme().muted_foreground
                            } else {
                                tone_fg(Tone::Warning)
                            }
                        }),
                ),
        )
        .child(action_cell)
}

fn overview_container_row(state: DockerState, c: ContainerView) -> View {
    let tone = containers::state_tone(&c.state);
    let badge = containers::state_label(&c.state);
    let st_logs = state.clone();
    let id = c.id.clone();
    let sid = c.short_id.clone();
    let name = c.name.clone();
    let log_name = name.clone();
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
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(status_badge(badge, move || tone))
                .child(
                    text(name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(tip)),
                )
                .child(
                    text(c.image.clone())
                        .max_w(px(240.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(c.image.clone())),
                )
                .child(
                    text(c.ports.clone())
                        .text_size(px(11.5))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(small_btn(
            t!("docker_ui.btn_logs"),
            || false,
            move || st_logs.open_logs(id.clone(), sid.clone(), log_name.clone()),
        ))
}

fn overview_compose_row(state: DockerState, p: ComposeProject) -> View {
    let tone = compose::compose_status_tone(&p.status);
    let badge = compose::compose_status_label(&p.status);
    let st_edit = state.clone();
    let has_files = !p.config_files.is_empty();
    let name = p.name.clone();

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(name)),
                )
                .child(status_badge(badge, move || tone))
                .child(status_badge(
                    t!(
                        "docker_ui.compose_containers_count",
                        count = p.containers.len()
                    ),
                    || Tone::Info,
                )),
        )
        .child(small_btn(
            t!("docker_ui.btn_edit_config"),
            move || !has_files,
            move || st_edit.open_compose_editor(p.name.clone(), p.config_files.clone()),
        ))
}

pub(super) fn overview_view(state: DockerState) -> View {
    let summary = state.summary;
    let containers = state.containers;
    let compose = state.compose_projects;
    let images = state.images;
    let volumes = state.volumes;
    let loaded = state.overview_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let st_refresh = state.clone();
    let st_disk = state.clone();
    let st_containers_tab = state.clone();
    let st_compose_tab = state.clone();

    let container_counts = move || {
        summary
            .get()
            .map(|s| (s.containers.running, s.containers.total))
            .unwrap_or((0, 0))
    };
    let container_tone = move || {
        let (running, total) = container_counts();
        containers::group_tone(running as usize, total as usize)
    };

    let st_running = state.clone();
    let st_compose_list = state.clone();

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            card()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(t!("docker_ui.overview_title"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("docker_ui.refreshing")
                        } else {
                            t!("docker_ui.refresh")
                        }
                    },
                    move || loading.get() || busy.get(),
                    move || st_refresh.load_tab(DockerTab::Overview, false),
                )),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .items_stretch()
                .flex_wrap()
                .gap(px(10.0))
                .child(stat_card(
                    t!("docker_ui.overview_containers_card"),
                    move || {
                        t!(
                            "docker_ui.stat_containers",
                            running = container_counts().0,
                            total = container_counts().1
                        )
                    },
                    Tone::Info,
                ))
                .child(stat_card(
                    t!("docker_ui.overview_images_card"),
                    move || {
                        t!(
                            "docker_ui.stat_images",
                            total = summary.get().map(|s| s.images.total).unwrap_or(0)
                        )
                    },
                    Tone::Info,
                ))
                .child(stat_card(
                    t!("docker_ui.overview_networks_card"),
                    move || {
                        t!(
                            "docker_ui.stat_networks",
                            total = summary.get().map(|s| s.networks.total).unwrap_or(0)
                        )
                    },
                    Tone::Info,
                ))
                .child(stat_card(
                    t!("docker_ui.overview_volumes_card"),
                    move || {
                        t!(
                            "docker_ui.stat_volumes",
                            total = summary.get().map(|s| s.volumes.total).unwrap_or(0)
                        )
                    },
                    Tone::Info,
                ))
                .child(when(
                    move || summary.get().is_some_and(|s| s.containers.stopped > 0),
                    move || {
                        stat_card(
                            t!("docker_ui.state_exited"),
                            move || {
                                summary
                                    .get()
                                    .map_or(0, |s| s.containers.stopped)
                                    .to_string()
                            },
                            Tone::Danger,
                        )
                    },
                ))
                .child(when(
                    move || summary.get().is_some_and(|s| s.containers.paused > 0),
                    move || {
                        stat_card(
                            t!("docker_ui.state_paused"),
                            move || summary.get().map_or(0, |s| s.containers.paused).to_string(),
                            Tone::Warning,
                        )
                    },
                )),
        )
        .child(
            card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .pt(px(10.0))
                        .child(
                            text(t!("docker_ui.disk_usage_title"))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        ),
                )
                .child(dynamic(move || {
                    let Some(summary) = summary.get() else {
                        return loading_state(t!("docker_ui.loading")).into_element();
                    };
                    if summary.disk_usage.is_empty() {
                        return view()
                            .w_full()
                            .px(px(12.0))
                            .pb(px(12.0))
                            .child(empty_state(t!("docker_ui.disk_usage_empty"), None, None))
                            .into_element();
                    }
                    view()
                        .w_full()
                        .flex_col()
                        .child(prune_options_bar(st_disk.clone()))
                        .child({
                            let mut table = table_panel().child(disk_usage_header());
                            for item in summary.disk_usage {
                                table = table.child(disk_usage_row(st_disk.clone(), item));
                            }
                            table
                        })
                        .into_element()
                })),
        )
        .child(
            card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .pt(px(10.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(t!("docker_ui.overview_running_title"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(status_badge(
                                    move || {
                                        t!(
                                            "docker_ui.stat_containers",
                                            running = container_counts().0,
                                            total = container_counts().1
                                        )
                                    },
                                    container_tone,
                                )),
                        )
                        .child(small_btn(
                            t!("docker_ui.overview_view_all"),
                            || false,
                            move || st_containers_tab.select_tab(DockerTab::Containers),
                        )),
                )
                .child(dynamic(move || {
                    let list = containers.get();
                    if !loaded.get() && loading.get() {
                        return loading_state(t!("docker_ui.loading")).into_element();
                    }
                    let rows: Rc<Vec<ContainerView>> = Rc::new(
                        list.into_iter()
                            .filter(|c| c.state.eq_ignore_ascii_case("running"))
                            .collect(),
                    );
                    if rows.is_empty() {
                        return empty_state(
                            t!("docker_ui.overview_running_empty"),
                            Some(t!("docker_ui.containers_empty").to_string()),
                            None,
                        )
                        .into_element();
                    }
                    let mut col = view().w_full().flex_col();
                    for c in rows.iter() {
                        col = col.child(overview_container_row(st_running.clone(), c.clone()));
                    }
                    col.into_element()
                })),
        )
        .child(
            card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .pt(px(10.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(t!("docker_ui.overview_compose_title"))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(status_badge(
                                    move || {
                                        t!(
                                            "docker_ui.overview_compose_count",
                                            count = compose.with(Vec::len)
                                        )
                                    },
                                    || Tone::Info,
                                )),
                        )
                        .child(small_btn(
                            t!("docker_ui.overview_view_all"),
                            || false,
                            move || st_compose_tab.select_tab(DockerTab::Compose),
                        )),
                )
                .child(dynamic(move || {
                    let list = compose.get();
                    if !loaded.get() && loading.get() {
                        return loading_state(t!("docker_ui.loading")).into_element();
                    }
                    if list.is_empty() {
                        return empty_state(
                            t!("docker_ui.overview_compose_empty"),
                            Some(t!("system3_docker_compose_empty").to_string()),
                            None,
                        )
                        .into_element();
                    }
                    let mut col = view().w_full().flex_col();
                    for p in &list {
                        col = col.child(overview_compose_row(st_compose_list.clone(), p.clone()));
                    }
                    col.into_element()
                })),
        )
        .child(when(
            move || {
                let lists_loaded = loaded.get();
                let dangling = images.with(|l| l.iter().filter(|i| i.dangling).count());
                let unused = volumes.with(|l| l.iter().filter(|v| v.dangling).count());
                lists_loaded && (dangling > 0 || unused > 0)
            },
            move || {
                inline_alert(
                    move || {
                        let dangling = images.with(|l| l.iter().filter(|i| i.dangling).count());
                        let unused = volumes.with(|l| l.iter().filter(|v| v.dangling).count());
                        format!(
                            "{} {} · {} {}",
                            t!("docker_ui.badge_dangling"),
                            dangling,
                            t!("docker_ui.badge_unused"),
                            unused
                        )
                    },
                    || Tone::Warning,
                )
            },
        ))
}

/// 运行环境只读视图：数据完全来自 `/summary`，没有守护进程配置写入接口。
pub(super) fn settings_view(state: DockerState) -> View {
    let summary = state.summary;
    let loading = state.summary_loading;
    let st_retry = state.clone();
    let unknown = || t!("common.unknown");

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            card()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(t!("docker_ui.settings_title"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("docker_ui.refreshing")
                        } else {
                            t!("docker_ui.redetect")
                        }
                    },
                    move || loading.get(),
                    move || st_retry.load_summary(false, true),
                )),
        )
        .child(
            card()
                .w_full()
                .flex_col()
                .px(px(14.0))
                .py(px(6.0))
                .child(kv_row(t!("docker_ui.settings_service_state"), move || {
                    if summary.get().is_some_and(|s| s.available) {
                        t!("docker_ui.settings_state_ok")
                    } else {
                        t!("docker_ui.settings_state_down")
                    }
                }))
                .child(kv_row(t!("docker_ui.settings_server_version"), move || {
                    summary
                        .get()
                        .and_then(|s| s.server_version)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(unknown)
                }))
                .child(kv_row(t!("docker_ui.settings_api_version"), move || {
                    summary
                        .get()
                        .and_then(|s| s.api_version)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(unknown)
                }))
                .child(kv_row(
                    t!("docker_ui.settings_compose_version"),
                    move || {
                        summary
                            .get()
                            .and_then(|s| s.compose_version)
                            .filter(|v| !v.trim().is_empty())
                            .unwrap_or_else(|| t!("docker_ui.compose_not_installed"))
                    },
                ))
                .child(kv_row(t!("docker_ui.settings_os"), move || {
                    summary
                        .get()
                        .and_then(|s| s.os)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(unknown)
                }))
                .child(kv_row(t!("docker_ui.settings_arch"), move || {
                    summary
                        .get()
                        .and_then(|s| s.arch)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(unknown)
                })),
        )
        .child(inline_alert(t!("docker_ui.settings_hint"), || Tone::Info))
}

/// 无后端接口模块的统一说明：明确标注不可用，不渲染伪造数据。
pub(super) fn unsupported_view(state: DockerState, tab: DockerTab) -> View {
    let (title, hint, action) = match tab {
        DockerTab::AppStore => (
            t!("docker_ui.tab_app_store"),
            t!("docker_ui.app_store_hint"),
            None,
        ),
        DockerTab::Websites => (
            t!("docker_ui.tab_websites"),
            t!("docker_ui.websites_hint"),
            None,
        ),
        DockerTab::RemoteImages => (
            t!("docker_ui.tab_remote_images"),
            t!("docker_ui.remote_images_hint"),
            Some((DockerTab::LocalImages, t!("docker_ui.go_tab_local_images"))),
        ),
        DockerTab::Registry => (
            t!("docker_ui.tab_registry"),
            t!("docker_ui.registry_hint"),
            None,
        ),
        _ => (
            t!("docker_ui.unavailable_module_title"),
            String::new(),
            None,
        ),
    };
    let st = state.clone();
    let mut node = card()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(title)
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(status_badge(
                    t!("docker_ui.unavailable_module_badge"),
                    || Tone::Muted,
                )),
        )
        .child(inline_alert(hint, || Tone::Warning));
    if let Some((target, label)) = action {
        node = node.child(button_secondary_state(
            label,
            || false,
            move || {
                st.select_tab(target);
            },
        ));
    }
    node
}
