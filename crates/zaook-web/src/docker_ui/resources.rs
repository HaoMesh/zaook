//! Docker 镜像 / 网络 / 数据卷标签页。

use nsh_base::theme;
use nsh_core::{prelude::*, t};

use super::*;
use crate::ui::{
    Tone, button_primary_state, button_secondary_state, card, field_group, inline_alert,
    status_badge, text_field,
};

// ---------------------------------------------------------------------------
// 镜像 tab
// ---------------------------------------------------------------------------

fn image_row(state: DockerState, img: ImageView) -> View {
    let busy = state.busy;
    let label_for_confirm = img
        .tags
        .first()
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| img.short_id.clone());

    let mut tags_row = view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .w_full()
        .min_w(px(0.0));
    if img.dangling {
        tags_row = tags_row.child(status_badge(t!("docker_ui.badge_dangling"), || {
            Tone::Warning
        }));
    }
    if img.tags.is_empty() {
        tags_row = tags_row.child(pill(t!("docker_ui.image_no_tag")));
    } else {
        for tag in &img.tags {
            tags_row = tags_row.child(pill(tag.clone()));
        }
    }

    let st_rm = state.clone();
    let id_rm = img.id.clone();

    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(tags_row)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(12.0))
                        .child(
                            text(img.short_id.clone())
                                .text_size(px(12.0))
                                .font_family(mono_font)
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(img.size.clone())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(img.created.clone())
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                ),
        )
        .child(small_danger_btn(
            t!("docker_ui.btn_remove"),
            move || busy.get(),
            move || {
                st_rm.open_confirm(ConfirmModal::ImageRemove {
                    id: id_rm.clone(),
                    label: label_for_confirm.clone(),
                });
            },
        ))
}

pub(super) fn images_view(state: DockerState) -> View {
    let images = state.images;
    let loaded = state.images_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();
    let st_pull = state.clone();

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(move || t!("docker_ui.images_total", total = images.with(Vec::len)))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(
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
                            move || st_refresh.load_tab(DockerTab::Images, false),
                        ))
                        .child(small_danger_btn(
                            t!("docker_ui.btn_prune_images"),
                            move || busy.get(),
                            move || st_prune.open_confirm(ConfirmModal::PruneImages),
                        )),
                ),
        )
        .child(dynamic(move || {
            let list = images.get();
            if !loaded.get() && loading.get() {
                return text(t!("docker_ui.loading"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            if list.is_empty() {
                return text(t!("docker_ui.images_empty"))
                    .text_size(px(13.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            let mut col = view().w_full().flex_col();
            for img in list {
                col = col.child(image_row(st_list.clone(), img));
            }
            col.into_element()
        }))
        .child(
            text(move || t!("docker_ui.images_total", total = images.with(Vec::len)))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

// ---------------------------------------------------------------------------
// 网络 tab
// ---------------------------------------------------------------------------

fn network_row(state: DockerState, net: NetworkView) -> View {
    let busy = state.busy;
    let st_rm = state.clone();
    let id_rm = net.id.clone();
    let name_rm = net.name.clone();

    let mut title_row = view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(net.name.clone())
                .max_w_full()
                .truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(net.short_id.clone())
                .text_size(px(12.0))
                .font_family(mono_font)
                .text_color(move || theme().muted_foreground),
        );
    if net.internal {
        title_row = title_row.child(status_badge(t!("docker_ui.badge_internal"), || Tone::Info));
    }
    if net.ipv6 {
        title_row = title_row.child(pill(t!("docker_ui.badge_ipv6")));
    }

    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(title_row)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(12.0))
                        .child(
                            text(t!(
                                "docker_ui.network_driver_scope",
                                driver = net.driver.clone(),
                                scope = net.scope.clone()
                            ))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(t!("docker_ui.network_containers", count = net.containers))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                ),
        )
        .child(small_danger_btn(
            t!("docker_ui.btn_remove"),
            move || busy.get(),
            move || {
                st_rm.open_confirm(ConfirmModal::NetworkRemove {
                    id: id_rm.clone(),
                    name: name_rm.clone(),
                });
            },
        ))
}

pub(super) fn networks_view(state: DockerState) -> View {
    let networks = state.networks;
    let loaded = state.networks_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let st_refresh = state.clone();
    let st_list = state.clone();

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(move || t!("docker_ui.networks_total", total = networks.with(Vec::len)))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(small_btn(
                    t!("docker_ui.refresh"),
                    move || loading.get() || busy.get(),
                    move || st_refresh.load_tab(DockerTab::Networks, false),
                )),
        )
        .child(dynamic(move || {
            let list = networks.get();
            if !loaded.get() && loading.get() {
                return text(t!("docker_ui.loading"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            if list.is_empty() {
                return text(t!("docker_ui.networks_empty"))
                    .text_size(px(13.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            let mut col = view().w_full().flex_col();
            for net in list {
                col = col.child(network_row(st_list.clone(), net));
            }
            col.into_element()
        }))
}

// ---------------------------------------------------------------------------
// 卷 tab
// ---------------------------------------------------------------------------

fn volume_row(state: DockerState, vol: VolumeView) -> View {
    let busy = state.busy;
    let st_rm = state.clone();
    let name_rm = vol.name.clone();

    let mut title_row = view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(vol.name.clone())
                .max_w_full()
                .truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(pill(t!(
            "docker_ui.volume_driver",
            driver = vol.driver.clone()
        )));
    if vol.dangling {
        title_row = title_row.child(status_badge(t!("docker_ui.badge_unused"), || Tone::Warning));
    }

    let mut detail_col = view().w_full().flex_col().gap(px(4.0));
    if !vol.mountpoint.trim().is_empty() {
        detail_col = detail_col.child(
            text(t!(
                "docker_ui.volume_mountpoint",
                path = vol.mountpoint.clone()
            ))
            .w_full()
            .truncate()
            .text_size(px(12.0))
            .font_family(mono_font)
            .text_color(move || theme().muted_foreground),
        );
    }
    if !vol.created_at.trim().is_empty() {
        detail_col = detail_col.child(
            text(t!(
                "docker_ui.volume_created",
                time = vol.created_at.clone()
            ))
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground),
        );
    }

    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(10.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .flex_1()
                .min_w(px(200.0))
                .max_w_full()
                .overflow_hidden()
                .flex_col()
                .gap(px(6.0))
                .child(title_row)
                .child(detail_col),
        )
        .child(small_danger_btn(
            t!("docker_ui.btn_remove"),
            move || busy.get(),
            move || {
                st_rm.open_confirm(ConfirmModal::VolumeRemove {
                    name: name_rm.clone(),
                });
            },
        ))
}

pub(super) fn volumes_view(state: DockerState) -> View {
    let volumes = state.volumes;
    let loaded = state.volumes_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let st_refresh = state.clone();
    let st_prune = state.clone();
    let st_list = state.clone();

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(move || t!("docker_ui.volumes_total", total = volumes.with(Vec::len)))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(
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
                ),
        )
        .child(dynamic(move || {
            let list = volumes.get();
            if !loaded.get() && loading.get() {
                return text(t!("docker_ui.loading"))
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            if list.is_empty() {
                return text(t!("docker_ui.volumes_empty"))
                    .text_size(px(13.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element();
            }
            let mut col = view().w_full().flex_col();
            for vol in list {
                col = col.child(volume_row(st_list.clone(), vol));
            }
            col.into_element()
        }))
}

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
            modal(
                520.0,
                card()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        text(t!("docker_ui.pull_title"))
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().card_foreground),
                    )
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
                    ))
                    .child(
                        view()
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
                                t!("docker_ui.pull_submit"),
                                move || busy.get(),
                                move || st_submit.submit_pull_image(),
                            )),
                    ),
                move || st_cancel_esc.close_pull_image(),
            )
        },
    )
}
