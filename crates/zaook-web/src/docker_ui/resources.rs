//! Docker 镜像 / 网络 / 数据卷标签页。

use std::rc::Rc;

use nsh_base::{
    DataTableCell, DataTableColumn, DataTableRows, data_table, table, table_body, table_cell,
    table_head, table_header, table_row, theme,
};
use nsh_core::{prelude::*, t};

use super::*;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, card, field_group,
    inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{table_panel, td, td_muted, th, toolbar};

/// 镜像筛选。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageFilter {
    All,
    Dangling,
}

/// 网络筛选。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NetworkFilter {
    All,
    Internal,
    Ipv6,
}

/// 数据卷筛选。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VolumeFilter {
    All,
    Unused,
}

// ---------------------------------------------------------------------------
// 镜像 tab
// ---------------------------------------------------------------------------

fn image_columns(state: DockerState, rows: Rc<Vec<ImageView>>) -> Vec<DataTableColumn> {
    let mut tags = dt_column("tags", t!("docker_ui.col_tags"), 260.0);
    tags.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        move |cell: &DataTableCell| {
            let (dangling, list) = rows
                .get(cell.row as usize)
                .map(|img| (img.dangling, img.tags.clone()))
                .unwrap_or((false, Vec::new()));
            let mut row = view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0));
            if dangling {
                row = row.child(status_badge(t!("docker_ui.badge_dangling"), || {
                    Tone::Warning
                }));
            }
            if list.is_empty() {
                row = row.child(status_badge(t!("docker_ui.image_no_tag"), || Tone::Muted));
            } else {
                for tag in list {
                    row = row.child(status_badge(tag, || Tone::Info));
                }
            }
            row.into_element()
        }
    }));

    let mut id = dt_column("id", t!("docker_ui.col_image_id"), 150.0);
    id.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        let state = state.clone();
        move |cell: &DataTableCell| {
            let Some(img) = rows.get(cell.row as usize).cloned() else {
                return view().into_element();
            };
            let short = img.short_id.clone();
            let full = img.id.clone();
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(short)
                        .text_size(px(12.0))
                        .font_family(mono_font)
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(full)),
                )
                .child(state.copy_resource(t!("system5_copy_id"), img.id))
                .into_element()
        }
    }));

    let size = dt_column("size", t!("docker_ui.col_size"), 100.0);
    let created = dt_column("created", t!("docker_ui.col_created"), 190.0);

    let mut actions = dt_column("actions", t!("docker_ui.col_actions"), 96.0);
    actions.selectable = Some(false);
    actions.resizable = Some(false);
    actions.movable = Some(false);
    actions.render_cell = Some(Renderer::new({
        let rows = rows.clone();
        let state = state.clone();
        move |cell: &DataTableCell| {
            let Some(img) = rows.get(cell.row as usize).cloned() else {
                return view().into_element();
            };
            let busy = state.busy;
            let st_rm = state.clone();
            let label = img
                .tags
                .first()
                .cloned()
                .filter(|tag| !tag.trim().is_empty())
                .unwrap_or_else(|| img.short_id.clone());
            let id_rm = img.id.clone();
            small_danger_btn(
                t!("docker_ui.btn_remove"),
                move || busy.get(),
                move || {
                    st_rm.open_confirm(ConfirmModal::ImageRemove {
                        id: id_rm.clone(),
                        label: label.clone(),
                    });
                },
            )
            .into_element()
        }
    }));

    vec![tags, id, size, created, actions]
}

pub(super) fn images_view(state: DockerState) -> View {
    let images = state.images;
    let loaded = state.images_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let filter = state.image_filter;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();
    let st_pull = state.clone();
    let dangling_count = move || images.with(|list| list.iter().filter(|img| img.dangling).count());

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
                    state.image_filter,
                    t!("docker_ui.images_filter_label"),
                    vec![
                        (ImageFilter::All, t!("docker_ui.filter_all")),
                        (ImageFilter::Dangling, t!("docker_ui.badge_dangling")),
                    ],
                ))
                .child(status_badge(
                    move || t!("docker_ui.images_total", total = images.with(Vec::len)),
                    || Tone::Info,
                ))
                .child(when(
                    move || dangling_count() > 0,
                    move || {
                        status_badge(
                            move || {
                                format!("{} {}", t!("docker_ui.badge_dangling"), dangling_count())
                            },
                            || Tone::Warning,
                        )
                    },
                )),
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(small_btn(
                    t!("docker_ui.pull_button"),
                    move || busy.get(),
                    move || st_pull.open_pull_image(),
                ))
                .child(small_btn(
                    t!("docker_ui.refresh"),
                    move || loading.get() || busy.get(),
                    move || st_refresh.load_tab(DockerTab::LocalImages, false),
                ))
                .child(small_danger_btn(
                    t!("docker_ui.btn_prune_images"),
                    move || busy.get(),
                    move || st_prune.open_confirm(ConfirmModal::PruneImages),
                )),
        ))
        .child(dynamic(move || {
            let list = images.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.images_empty"),
                    Some(t!("system3_docker_images_empty").to_string()),
                    Some(
                        small_btn(
                            t!("docker_ui.refresh"),
                            move || loading.get() || busy.get(),
                            move || st.load_tab(DockerTab::LocalImages, false),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let rows: Vec<ImageView> = list
                .into_iter()
                .filter(|img| match filter.get() {
                    ImageFilter::All => true,
                    ImageFilter::Dangling => img.dangling,
                })
                .collect();
            if rows.is_empty() {
                let st_clear = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.images_filter_empty"),
                    None,
                    Some(
                        button_secondary_state(
                            t!("docker_ui.filter_all"),
                            || false,
                            move || st_clear.image_filter.set(ImageFilter::All),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let rows = Rc::new(rows);
            let data = DataTableRows::new(rows.len())
                .texts("tags", rows.iter().map(|img| img.tags.join(", ")))
                .texts("id", rows.iter().map(|img| img.short_id.clone()))
                .texts("size", rows.iter().map(|img| img.size.clone()))
                .texts("created", rows.iter().map(|img| img.created.clone()));
            data_table()
                .w_full()
                .h(px(420.0))
                .row_height(px(36.0))
                .header_height(px(30.0))
                .columns(image_columns(st_list.clone(), rows.clone()))
                .data(data)
                .row_selectable(false)
                .column_selectable(false)
                .row_header(false)
                .resizable_columns(false)
                .movable_columns(false)
                .styles(dt_styles())
                .accessibility_label(t!("docker_ui.images_table_label"))
                .into_element()
        }))
}

// ---------------------------------------------------------------------------
// 网络 tab
// ---------------------------------------------------------------------------

fn network_row(state: DockerState, net: NetworkView) -> impl IntoElement {
    let busy = state.busy;
    let st_rm = state.clone();
    let id_rm = net.id.clone();
    let name_rm = net.name.clone();
    let label = net.name.clone();
    let short = net.short_id.clone();
    let full = net.id.clone();

    let mut badges = view().flex_row().items_center().flex_wrap().gap(px(6.0));
    if net.internal {
        badges = badges.child(status_badge(t!("docker_ui.badge_internal"), || Tone::Info));
    }
    if net.ipv6 {
        badges = badges.child(status_badge(t!("docker_ui.badge_ipv6"), || Tone::Info));
    }

    table_row()
        .w_full()
        .min_w(px(0.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .flex_1()
                .min_w(px(200.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    text(label.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(label)),
                )
                .child(
                    text(short)
                        .text_size(px(11.0))
                        .font_family(mono_font)
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(full)),
                )
                .child(state.copy_resource(t!("system5_copy_id"), net.id))
                .child(badges),
        )
        .child(table_cell().w(px(220.0)).flex_none().child(td(t!(
            "docker_ui.network_driver_scope",
            driver = net.driver,
            scope = net.scope
        ))))
        .child(table_cell().w(px(120.0)).flex_none().child(td_muted(t!(
            "docker_ui.network_containers",
            count = net.containers
        ))))
        .child(
            table_cell()
                .w(px(96.0))
                .flex_none()
                .justify_end()
                .child(small_danger_btn(
                    t!("docker_ui.btn_remove"),
                    move || busy.get(),
                    move || {
                        st_rm.open_confirm(ConfirmModal::NetworkRemove {
                            id: id_rm.clone(),
                            name: name_rm.clone(),
                        });
                    },
                )),
        )
}

pub(super) fn networks_view(state: DockerState) -> View {
    let networks = state.networks;
    let loaded = state.networks_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let filter = state.network_filter;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();
    let internal_count =
        move || networks.with(|list| list.iter().filter(|net| net.internal).count());
    let ipv6_count = move || networks.with(|list| list.iter().filter(|net| net.ipv6).count());

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(toolbar(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(filter_group(
                    state.network_filter,
                    t!("docker_ui.networks_filter_label"),
                    vec![
                        (NetworkFilter::All, t!("docker_ui.filter_all")),
                        (NetworkFilter::Internal, t!("docker_ui.badge_internal")),
                        (NetworkFilter::Ipv6, t!("docker_ui.badge_ipv6")),
                    ],
                ))
                .child(status_badge(
                    move || t!("docker_ui.networks_total", total = networks.with(Vec::len)),
                    || Tone::Info,
                ))
                .child(when(
                    move || internal_count() > 0,
                    move || {
                        status_badge(
                            move || {
                                format!("{} {}", t!("docker_ui.badge_internal"), internal_count())
                            },
                            || Tone::Info,
                        )
                    },
                ))
                .child(when(
                    move || ipv6_count() > 0,
                    move || {
                        status_badge(
                            move || format!("{} {}", t!("docker_ui.badge_ipv6"), ipv6_count()),
                            || Tone::Info,
                        )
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
                    move || st_refresh.load_tab(DockerTab::Networks, false),
                ))
                .child(small_danger_btn(
                    t!("docker_ui.btn_prune_networks"),
                    move || busy.get(),
                    move || st_prune.open_confirm(ConfirmModal::PruneNetworks),
                )),
        ))
        .child(dynamic(move || {
            let list = networks.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.networks_empty"),
                    Some(t!("system3_docker_networks_empty").to_string()),
                    Some(
                        small_btn(
                            t!("docker_ui.refresh"),
                            move || loading.get() || busy.get(),
                            move || st.load_tab(DockerTab::Networks, false),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let rows: Vec<NetworkView> = list
                .into_iter()
                .filter(|net| match filter.get() {
                    NetworkFilter::All => true,
                    NetworkFilter::Internal => net.internal,
                    NetworkFilter::Ipv6 => net.ipv6,
                })
                .collect();
            if rows.is_empty() {
                let st_clear = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.networks_filter_empty"),
                    None,
                    Some(
                        button_secondary_state(
                            t!("docker_ui.filter_all"),
                            || false,
                            move || st_clear.network_filter.set(NetworkFilter::All),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            table_panel()
                .child(
                    scroll().horizontal().w_full().min_w(px(0.0)).child(
                        table()
                            .w_full()
                            .min_w(px(680.0))
                            .flex_col()
                            .accessibility_label(t!("docker_ui.networks_table_label"))
                            .child(
                                table_header().w_full().min_w(px(0.0)).flex_col().child(
                                    table_row()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .h(px(34.0))
                                        .flex_none()
                                        .items_center()
                                        .gap(px(12.0))
                                        .px(px(12.0))
                                        .border_b_1()
                                        .border_color(move || theme().border)
                                        .bg(move || theme().background)
                                        .child(
                                            table_head()
                                                .flex_1()
                                                .min_w(px(200.0))
                                                .child(th(t!("docker_ui.col_name"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(220.0))
                                                .flex_none()
                                                .child(th(t!("docker_ui.col_driver_scope"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(120.0))
                                                .flex_none()
                                                .child(th(t!("docker_ui.col_containers"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(96.0))
                                                .flex_none()
                                                .justify_end()
                                                .child(th(t!("docker_ui.col_actions"))),
                                        ),
                                ),
                            )
                            .child(
                                table_body().w_full().min_w(px(0.0)).flex_col().children(
                                    rows.iter()
                                        .map(|net| network_row(st_list.clone(), net.clone())),
                                ),
                            ),
                    ),
                )
                .into_element()
        }))
}

// ---------------------------------------------------------------------------
// 卷 tab
// ---------------------------------------------------------------------------

fn volume_row(state: DockerState, vol: VolumeView) -> impl IntoElement {
    let busy = state.busy;
    let st_rm = state.clone();
    let name_rm = vol.name.clone();
    let label = vol.name.clone();
    let mountpoint = vol.mountpoint.clone();

    let mut badges = view().flex_row().items_center().flex_wrap().gap(px(6.0));
    badges = badges.child(status_badge(
        t!("docker_ui.volume_driver", driver = vol.driver.clone()),
        || Tone::Info,
    ));
    if vol.dangling {
        badges = badges.child(status_badge(t!("docker_ui.badge_unused"), || Tone::Warning));
    }

    let mut path_cell = table_cell()
        .flex_1()
        .min_w(px(200.0))
        .flex_row()
        .items_center()
        .gap(px(6.0));
    if mountpoint.trim().is_empty() {
        path_cell = path_cell.child(td_muted(t!("common.unknown")));
    } else {
        let shown = mountpoint.clone();
        path_cell = path_cell
            .child(
                text(t!("docker_ui.volume_mountpoint", path = shown.clone()))
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(12.0))
                    .font_family(mono_font)
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text_tooltip(t!(
                        "docker_ui.volume_mountpoint",
                        path = shown
                    ))),
            )
            .child(state.copy_resource(t!("files_ui.copy_path"), mountpoint));
    }

    table_row()
        .w_full()
        .min_w(px(0.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            table_cell()
                .flex_1()
                .min_w(px(220.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(label.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text_tooltip(label)),
                )
                .child(badges),
        )
        .child(path_cell)
        .child(table_cell().w(px(190.0)).flex_none().child(td_muted(
            if vol.created_at.trim().is_empty() {
                t!("common.unknown")
            } else {
                t!("docker_ui.volume_created", time = vol.created_at)
            },
        )))
        .child(
            table_cell()
                .w(px(96.0))
                .flex_none()
                .justify_end()
                .child(small_danger_btn(
                    t!("docker_ui.btn_remove"),
                    move || busy.get(),
                    move || {
                        st_rm.open_confirm(ConfirmModal::VolumeRemove {
                            name: name_rm.clone(),
                        });
                    },
                )),
        )
}

pub(super) fn volumes_view(state: DockerState) -> View {
    let volumes = state.volumes;
    let loaded = state.volumes_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let filter = state.volume_filter;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();
    let unused_count = move || volumes.with(|list| list.iter().filter(|vol| vol.dangling).count());

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(toolbar(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(filter_group(
                    state.volume_filter,
                    t!("docker_ui.volumes_filter_label"),
                    vec![
                        (VolumeFilter::All, t!("docker_ui.filter_all")),
                        (VolumeFilter::Unused, t!("docker_ui.badge_unused")),
                    ],
                ))
                .child(status_badge(
                    move || t!("docker_ui.volumes_total", total = volumes.with(Vec::len)),
                    || Tone::Info,
                ))
                .child(when(
                    move || unused_count() > 0,
                    move || {
                        status_badge(
                            move || format!("{} {}", t!("docker_ui.badge_unused"), unused_count()),
                            || Tone::Warning,
                        )
                    },
                )),
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(small_btn(
                    t!("docker_ui.refresh"),
                    move || loading.get() || busy.get(),
                    move || st_refresh.load_tab(DockerTab::Volumes, false),
                ))
                .child(small_danger_btn(
                    t!("docker_ui.btn_prune_volumes"),
                    move || busy.get(),
                    move || st_prune.open_confirm(ConfirmModal::PruneVolumes),
                )),
        ))
        .child(dynamic(move || {
            let list = volumes.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.volumes_empty"),
                    Some(t!("system3_docker_volumes_empty").to_string()),
                    Some(
                        small_btn(
                            t!("docker_ui.refresh"),
                            move || loading.get() || busy.get(),
                            move || st.load_tab(DockerTab::Volumes, false),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let rows: Vec<VolumeView> = list
                .into_iter()
                .filter(|vol| match filter.get() {
                    VolumeFilter::All => true,
                    VolumeFilter::Unused => vol.dangling,
                })
                .collect();
            if rows.is_empty() {
                let st_clear = st_list.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.volumes_filter_empty"),
                    None,
                    Some(
                        button_secondary_state(
                            t!("docker_ui.filter_all"),
                            || false,
                            move || st_clear.volume_filter.set(VolumeFilter::All),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            table_panel()
                .child(
                    scroll().horizontal().w_full().min_w(px(0.0)).child(
                        table()
                            .w_full()
                            .min_w(px(760.0))
                            .flex_col()
                            .accessibility_label(t!("docker_ui.volumes_table_label"))
                            .child(
                                table_header().w_full().min_w(px(0.0)).flex_col().child(
                                    table_row()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .h(px(34.0))
                                        .flex_none()
                                        .items_center()
                                        .gap(px(12.0))
                                        .px(px(12.0))
                                        .border_b_1()
                                        .border_color(move || theme().border)
                                        .bg(move || theme().background)
                                        .child(
                                            table_head()
                                                .flex_1()
                                                .min_w(px(220.0))
                                                .child(th(t!("docker_ui.col_name"))),
                                        )
                                        .child(
                                            table_head()
                                                .flex_1()
                                                .min_w(px(200.0))
                                                .child(th(t!("docker_ui.col_mountpoint"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(190.0))
                                                .flex_none()
                                                .child(th(t!("docker_ui.col_created"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(96.0))
                                                .flex_none()
                                                .justify_end()
                                                .child(th(t!("docker_ui.col_actions"))),
                                        ),
                                ),
                            )
                            .child(
                                table_body().w_full().min_w(px(0.0)).flex_col().children(
                                    rows.iter()
                                        .map(|vol| volume_row(st_list.clone(), vol.clone())),
                                ),
                            ),
                    ),
                )
                .into_element()
        }))
}

// ---------------------------------------------------------------------------
// 拉取镜像弹窗
// ---------------------------------------------------------------------------

pub(super) fn pull_overlay(state: DockerState) -> impl IntoElement {
    let open = state.pull_open;
    let image = state.pull_image;
    let error = state.pull_error;
    let busy = state.pull_busy;

    when(
        move || open.get(),
        move || {
            let st_submit = state.clone();
            let st_cancel_btn = state.clone();
            let st_cancel_esc = state.clone();
            let st_image = state.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || st_cancel_esc.close_pull_image());
            let body = card()
                .w_full()
                .gap(px(10.0))
                .child(field_group(
                    t!("docker_ui.pull_image").to_string(),
                    text_field("nginx:latest".to_string(), image, move |v| {
                        st_image.pull_image.set(v)
                    }),
                    None,
                ))
                .child(when(
                    move || busy.get(),
                    move || {
                        text(t!("docker_ui.saving"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                    },
                ))
                .child(when(
                    move || error.get().is_some(),
                    move || {
                        inline_alert(
                            move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                            || Tone::Danger,
                        )
                    },
                ));
            let footer = view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    t!("docker_ui.cancel"),
                    move || busy.get(),
                    move || st_cancel_btn.close_pull_image(),
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("infra4_processing")
                        } else {
                            t!("docker_ui.pull_submit")
                        }
                    },
                    move || busy.get(),
                    move || st_submit.submit_pull_image(),
                ));
            modal_frame(
                ModalFrame::new(t!("docker_ui.pull_title"), 520.0, on_close, body).footer(footer),
            )
        },
    )
}
