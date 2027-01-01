//! 应用市场：基于同一份目录做本地筛选，卡片和列表共用状态与入口。
use super::*;
use nsh_base::{radio, radio_group};

use crate::ui::icon_button;
use crate::ui_layout::{action_group, empty_state, text_tooltip, toolbar};

const SOURCES: &[(&str, &str)] = &[
    ("", "apps_ui.section_all"),
    ("docker", "apps_ui.source_docker"),
    ("apt", "apps_ui.source_apt"),
    ("builtin", "apps_ui.source_builtin"),
    ("plugin", "apps_ui.source_plugin"),
];

const CATEGORIES: &[(&str, &str)] = &[
    ("", "apps_ui.cat_all"),
    ("web", "apps_ui.cat_web"),
    ("database", "apps_ui.cat_database"),
    ("development", "apps_ui.cat_development"),
    ("monitor", "apps_ui.cat_monitor"),
    ("system", "apps_ui.cat_system"),
    ("security", "apps_ui.cat_security"),
    ("storage", "apps_ui.cat_storage"),
    ("network", "apps_ui.cat_network"),
    ("container", "apps_ui.cat_container"),
    ("mail", "apps_ui.cat_mail"),
    ("plugin", "apps_ui.cat_plugin"),
    ("core", "apps_ui.cat_core"),
    ("example", "apps_ui.cat_example"),
];

const STATES: &[(&str, &str)] = &[
    ("all", "apps_ui.filter_state"),
    ("active", "apps_ui.filter_active"),
    ("inactive", "apps_ui.filter_inactive"),
    ("updates", "apps_ui.filter_updates"),
    ("attention", "apps_ui.filter_attention"),
    ("external", "apps_ui.owner_external"),
];

pub(super) fn category_label(category: &str) -> String {
    if category.is_empty() {
        return t!("common.unknown");
    }
    CATEGORIES
        .iter()
        .find(|(key, _)| *key == category)
        .map_or_else(|| category.to_owned(), |(_, label)| t!(*label))
}

fn supports(app: &AppSummary, driver: &str) -> bool {
    driver.is_empty() || app.variants.iter().any(|v| v.driver == driver)
}

fn needs_attention(app: &AppSummary) -> bool {
    matches!(app.availability.as_str(), "blocked" | "unsupported")
        || (app_active(app)
            && (app.observed_state == "stopped"
                || matches!(
                    app.health.status.as_str(),
                    "unhealthy" | "unavailable" | "degraded"
                )))
}

fn matches_state(app: &AppSummary, state: &str) -> bool {
    match state {
        "active" => app_active(app),
        "inactive" => !app_active(app),
        "updates" => can_update(app),
        "attention" => needs_attention(app),
        "external" => app.ownership == "external",
        _ => true,
    }
}

fn matches_term(app: &AppSummary, term: &str) -> bool {
    let ascii = term.bytes().any(|b| b.is_ascii_alphabetic());
    let contains = |field: &str| {
        field.contains(term)
            || (ascii
                && field
                    .as_bytes()
                    .windows(term.len())
                    .any(|w| w.eq_ignore_ascii_case(term.as_bytes())))
    };
    contains(&app.name)
        || contains(&app.id)
        || contains(&app.description)
        || contains(&app.category)
        || app.tags.iter().any(|tag| contains(tag))
        || app.page_slugs.iter().any(|slug| contains(slug))
        || app.variants.iter().any(|v| contains(&v.driver))
}

pub(super) fn filtered_items<'a>(
    items: &'a [AppSummary],
    query: &str,
    category: &str,
    driver: &str,
    state: &str,
    sort: &str,
) -> Vec<&'a AppSummary> {
    let terms = query.split_whitespace();
    let mut list: Vec<_> = items
        .iter()
        .filter(|app| {
            (category.is_empty() || app.category == category)
                && supports(app, driver)
                && matches_state(app, state)
                && terms.clone().all(|term| matches_term(app, term))
        })
        .collect();
    match sort {
        "name" => list.sort_by_cached_key(|a| a.name.to_lowercase()),
        "state" => list.sort_by_key(|a| !app_active(a)),
        // 市场优先展示软件和容器，面板功能随后，锁定的核心项最后。
        _ => list.sort_by_key(|a| (a.core, !is_system_app(a), !supports(a, "docker"))),
    }
    list
}

/// 单一过滤快照：列数与视图切换只重排切片，不再重复筛选。
fn filtered_snapshot(inner: &AppsInner) -> Memo<Vec<Rc<AppSummary>>> {
    let items = inner.items;
    let search = inner.search;
    let category = inner.category;
    let driver = inner.driver;
    let status = inner.status;
    let sort = inner.sort;
    computed(move || {
        let query = search.get();
        let cat = category.get();
        let src = driver.get();
        let st = status.get();
        let order = sort.get();
        items
            .with(|list| {
                filtered_items(list, &query, cat, src, &st, order)
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .map(Rc::new)
            .collect()
    })
}

fn source_tabs(inner: &AppsInner) -> impl IntoElement {
    let items = inner.items;
    let driver = inner.driver;
    let page = inner.page;
    radio_group()
        .accessibility_label(t!("apps_ui.source_filter_label"))
        .flex_row()
        .flex_wrap()
        .max_w_full()
        .items_center()
        .gap(px(4.0))
        .children(SOURCES.iter().map(|&(key, label)| {
            let selected = move || driver.get() == key;
            radio()
                .checked(selected)
                .on_change(move |checked: &bool| {
                    if *checked {
                        driver.set(key);
                        page.set(1);
                    }
                })
                .h(px(32.0))
                .px(px(10.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .rounded(px(7.0))
                .bg(move || {
                    if selected() {
                        theme().primary.opacity(0.12)
                    } else {
                        theme().background
                    }
                })
                .hover(|s| s.bg(move || theme().accent))
                .child(
                    text(t!(label))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || {
                            if selected() {
                                theme().primary
                            } else {
                                theme().foreground
                            }
                        }),
                )
                .child(
                    text(move || {
                        items.with(|list| {
                            if list.is_empty() {
                                String::new()
                            } else {
                                list.iter().filter(|a| supports(a, key)).count().to_string()
                            }
                        })
                    })
                    .text_size(px(11.5))
                    .text_color(move || {
                        if selected() {
                            theme().primary
                        } else {
                            theme().muted_foreground
                        }
                    }),
                )
        }))
}

fn environment(summary: &CapabilitySummary) -> View {
    let environment =
        action_group()
            .max_w_full()
            .children([&summary.os, &summary.arch].into_iter().map(|value| {
                let unknown = value.trim().is_empty();
                let label = if unknown {
                    t!("platform6_unknown")
                } else {
                    value.clone()
                };
                status_badge(
                    label,
                    move || if unknown { Tone::Muted } else { Tone::Info },
                )
            }));
    let details = t!(
        "apps_ui.memory_summary",
        free = summary.mem_available_mb,
        total = summary.mem_total_mb
    );
    view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(environment)
        .child(
            text(details)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .children(summary.capabilities.iter().map(|cap| {
                    let tone = if cap.available {
                        Tone::Success
                    } else {
                        Tone::Warning
                    };
                    view()
                        .min_w(px(200.0))
                        .max_w_full()
                        .flex_1()
                        .flex_col()
                        .items_start()
                        .gap(px(4.0))
                        .child(status_badge(cap_label(&cap.id), move || tone))
                        .child(
                            text(cap.detail.clone())
                                .text_size(px(11.5))
                                .text_color(move || theme().muted_foreground),
                        )
                })),
        )
}

fn state_select(status: Signal<String>, page: Signal<usize>) -> View {
    let entries = STATES
        .iter()
        .map(|&(key, label)| SelectItem::new(key, t!(label)))
        .collect::<Vec<_>>();
    let trigger = view()
        .w_full()
        .h(px(30.))
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(9.))
        .rounded(px(6.))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().card)
        .child(
            text(move || {
                status.with(|val| {
                    let label = STATES
                        .iter()
                        .find(|(s, _)| *s == val.as_str())
                        .map_or(STATES[0].1, |(_, l)| *l);
                    t!(label)
                })
            })
            .text_size(px(12.))
            .text_color(move || theme().foreground),
        )
        .child(ui_icon(Icon::ChevronDown, 14.).text_color(move || theme().muted_foreground));
    view().w(px(132.)).child(
        select()
            .w_full()
            .items(entries)
            .accessibility_label(t!("apps_ui.filter_state"))
            .trigger(trigger)
            .popup_class("rounded-md border border-border bg-card p-1")
            .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
            .value(move || status.get())
            .on_change(move |option: &Option<SharedString>| {
                if let Some(next) = option {
                    status.set(next.to_string());
                    page.set(1);
                }
            }),
    )
}

fn filters(inner: &Rc<AppsInner>) -> View {
    let search = inner.search;
    let category = inner.category;
    let driver = inner.driver;
    let status = inner.status;
    let sort = inner.sort;
    let page = inner.page;
    let items = inner.items;
    let compact = inner.compact;
    let reset = inner.clone();
    view()
        .w_full()
        .flex_col()
        .gap(px(12.))
        .child(dynamic(move || {
            items.with(|list| {
                view().w_full().flex_row().flex_wrap().gap(px(6.)).children(
                    CATEGORIES
                        .iter()
                        .filter(|&&(key, _)| {
                            key.is_empty() || list.iter().any(|app| app.category == key)
                        })
                        .map(|&(key, label)| {
                            filter_chip(
                                t!(label),
                                move || category.get() == key,
                                move || {
                                    category.set(key);
                                    page.set(1);
                                },
                            )
                        }),
                )
            })
        }))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(218.))
                        .max_w_full()
                        .child(text_field(
                            t!("apps_ui.search_placeholder"),
                            search,
                            move |v| {
                                search.set(v);
                                page.set(1);
                            },
                        )),
                )
                .child(state_select(status, page))
                .child(button_secondary_state(
                    move || t!("apps_ui.sort_cycle", label = sort_label(sort.get())),
                    || false,
                    move || {
                        sort.set(match sort.get_untracked() {
                            "default" => "name",
                            "name" => "state",
                            _ => "default",
                        });
                        page.set(1);
                    },
                ))
                .child(button_secondary_state(
                    t!("apps_ui.reset"),
                    move || {
                        search.with(String::is_empty)
                            && category.get().is_empty()
                            && driver.get().is_empty()
                            && status.with(|value| value == "all")
                            && sort.get() == "default"
                    },
                    move || reset.clear_filters(),
                ))
                .child(
                    action_group()
                        .child(
                            icon_button(
                                Icon::LayoutGrid,
                                t!("apps_ui.grid_view"),
                                move || !compact.get(),
                                || false,
                                move || compact.set(false),
                            )
                            .tooltip(text_tooltip(t!("apps_ui.grid_view"))),
                        )
                        .child(
                            icon_button(
                                Icon::List,
                                t!("apps_ui.list_view"),
                                move || compact.get(),
                                || false,
                                move || compact.set(true),
                            )
                            .tooltip(text_tooltip(t!("apps_ui.list_view"))),
                        ),
                ),
        )
}

fn summary_badges(inner: &Rc<AppsInner>) -> AnyElement {
    let items = inner.items;
    let loading = inner.loading;
    dynamic(move || {
        let list = items.get();
        if list.is_empty() && loading.get() {
            return view().child(status_badge(t!("platform3_apps_loading"), || Tone::Info));
        }
        let total = list.len();
        let active = list.iter().filter(|app| app_active(app)).count();
        let attention = list.iter().filter(|app| needs_attention(app)).count();
        let updates = list.iter().filter(|app| can_update(app)).count();
        let mut row = view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                format!("{} {}", t!("apps_ui.filter_all"), total),
                || Tone::Info,
            ))
            .child(status_badge(
                format!("{} {}", t!("apps_ui.state_enabled"), active),
                || Tone::Success,
            ));
        if attention > 0 {
            row = row.child(status_badge(
                format!("{} {}", t!("apps_ui.filter_attention"), attention),
                || Tone::Warning,
            ));
        }
        if updates > 0 {
            row = row.child(status_badge(
                format!("{} {}", t!("apps_ui.filter_updates"), updates),
                || Tone::Warning,
            ));
        }
        row
    })
}

pub(super) fn body(state: AppsState) -> View {
    let inner = &state.inner;
    let caps = inner.caps;
    let loading = inner.loading;
    let busy = inner.busy;
    let plan = inner.plan;
    let detail = inner.detail;
    let error = inner.error;
    let notice = inner.notice;
    let show_caps = signal(false);
    let refresh = state.clone();
    let columns = signal(1usize);
    let pager = PageState::new(filtered_snapshot(inner), inner.page, inner.page_size);
    let cards = state.clone();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .on_layout(move |bounds: &Bounds<Points>| {
            let count = ((bounds.size.width.0 + 12.) / 332.).floor().clamp(1., 4.) as usize;
            if columns.get_untracked() != count {
                columns.set(count);
            }
        })
        .child(toolbar(
            source_tabs(inner),
            action_group()
                .child(button_secondary_state(
                    move || {
                        caps.with(|summary| {
                            let missing = summary.as_ref().map_or(0, |v| {
                                v.capabilities.iter().filter(|c| !c.available).count()
                            });
                            if missing > 0 {
                                t!("apps_ui.env_missing", n = missing)
                            } else if show_caps.get() {
                                t!("apps_ui.hide_env")
                            } else {
                                t!("apps_ui.environment")
                            }
                        })
                    },
                    move || caps.with(Option::is_none),
                    move || show_caps.update(|v| *v = !*v),
                ))
                .child(button_secondary_state(
                    working_label(t!("common.refresh"), move || loading.get()),
                    move || loading.get(),
                    move || refresh.load(),
                )),
        ))
        .child(summary_badges(inner))
        .child(when(
            move || show_caps.get(),
            move || dynamic(move || caps.with(|v| v.as_ref().map(environment))),
        ))
        .child(filters(inner))
        .child(when(
            move || busy.get() && plan.with(Option::is_none) && detail.with(Option::is_none),
            || loading_state(t!("infra4_processing")),
        ))
        .child(when(
            move || error.with(Option::is_some),
            move || inline_alert(move || error.get().unwrap_or_default(), || Tone::Danger),
        ))
        .child(when(
            move || notice.with(Option::is_some),
            move || inline_alert(move || notice.get().unwrap_or_default(), || Tone::Success),
        ))
        .child(dynamic(move || {
            let i = &cards.inner;
            let count = columns.get();
            let compact_view = i.compact.get();
            if i.items.with(Vec::is_empty) {
                if loading.get() {
                    return loading_state(t!("platform3_apps_loading"));
                }
                if error.with(Option::is_some) {
                    return view();
                }
                let reload = cards.clone();
                return empty_state(
                    t!("apps_ui.no_catalog"),
                    Some(t!("platform3_apps_no_catalog_desc")),
                    Some(
                        button_secondary_state(
                            t!("common.refresh"),
                            move || loading.get(),
                            move || reload.load(),
                        )
                        .into_element(),
                    ),
                );
            }
            let snapshot = pager.filter.get();
            let total = snapshot.len();
            if total == 0 {
                let reset = i.clone();
                return empty_state(
                    t!("apps_ui.empty"),
                    Some(t!("apps_ui.empty_hint")),
                    Some(
                        button_secondary(t!("apps_ui.reset"), move || reset.clear_filters())
                            .into_element(),
                    ),
                );
            }
            let size = i.page_size.get().max(1);
            let current = pager.current.get();
            let start = (current - 1) * size;
            let slice = snapshot[start..(start + size).min(total)]
                .iter()
                .map(|app| app.as_ref())
                .collect::<Vec<_>>();
            view()
                .w_full()
                .flex_col()
                .gap(px(12.0))
                .child(if compact_view {
                    app_list(&cards, &slice, count == 1)
                } else {
                    gallery(&cards, &slice, count)
                })
        }))
        .child(pagination_bar(pager))
}

fn gallery(state: &AppsState, list: &[&AppSummary], columns: usize) -> View {
    let mut grid = view().w_full().flex_col().gap(px(12.));
    for chunk in list.chunks(columns) {
        let mut row = view().w_full().flex_row().items_stretch().gap(px(12.));
        for app in chunk {
            row = row.child(app_card(state, app));
        }
        // 末行不足时保持和上方相同的列宽。
        for _ in chunk.len()..columns {
            row = row.child(view().flex_1());
        }
        grid = grid.child(row);
    }
    grid
}

fn app_heading(state: &AppsState, app: &AppSummary, size: f32) -> impl IntoElement {
    let open = state.clone();
    let id = app.id.clone();
    let busy = state.inner.busy;
    let category = category_label(&app.category);
    let category_tone = if app.category.is_empty() {
        Tone::Muted
    } else {
        Tone::Info
    };
    let delivery = delivery_names(app);
    button()
        .flex_1()
        .min_w(px(0.))
        .flex_row()
        .items_center()
        .gap(px(10.))
        .disabled(move || busy.get())
        .accessibility_label(format!("{} · {}", t!("apps_ui.btn_detail"), app.name))
        .on_press(move || open.open_detail(id.clone(), "overview"))
        .child(app_icon(&app.id, &app.name, &app.category, size))
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex_col()
                .gap(px(3.))
                .child(
                    text(app.name.clone())
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground)
                        .truncate()
                        .tooltip(text_tooltip(app.name.clone())),
                )
                .child(
                    action_group()
                        .max_w_full()
                        .child(status_badge(category, move || category_tone))
                        .child(status_badge(delivery, || Tone::Info)),
                ),
        )
}

fn state_badge(app: &AppSummary) -> View {
    let (label, tone) = app_status(app);
    status_badge(label, move || tone).flex_none()
}

fn caption(app: &AppSummary, driver: &str) -> View {
    let info = if app.ownership == "external" {
        t!("apps_ui.owner_external")
    } else if needs_attention(app) && !app.health.message.is_empty() {
        app.health.message.clone()
    } else if !app.version.is_empty() {
        format_version(&app.version)
    } else if let Some(variant) = app
        .variants
        .iter()
        .find(|v| !driver.is_empty() && v.driver == driver)
        .or_else(|| app.variants.first())
        && let Some(version) = variant.versions.first()
    {
        format_version(version)
    } else {
        app.id.clone()
    };
    view().flex_1().min_w(px(0.)).child(
        text(info.clone())
            .text_size(px(11.5))
            .text_color(move || theme().muted_foreground)
            .truncate()
            .tooltip(text_tooltip(info)),
    )
}

fn quick_actions(state: &AppsState, app: &AppSummary) -> View {
    let open = state.clone();
    let id = app.id.clone();
    let busy_signal = state.inner.busy;
    let busy = move || busy_signal.get();
    let mut actions = action_group().child(button_secondary_state(
        t!("apps_ui.btn_detail"),
        busy,
        move || {
            open.open_detail(id.clone(), "overview");
        },
    ));
    if app.enabled
        && app.id.starts_with("panel.")
        && let Some(slug) = app.page_slugs.first()
    {
        let slug = slug.clone();
        return actions.child(button_secondary(t!("apps_ui.open"), move || {
            crate::navigate(&slug)
        }));
    }
    if app.ownership == "external" || !allowed("apps.manage") {
        return actions;
    }
    let open = state.clone();
    let id = app.id.clone();
    if can_update(app) {
        actions = actions.child(button_primary_state(
            t!("apps_ui.action_update"),
            busy,
            move || open.open_detail(id.clone(), "versions"),
        ));
    } else if !is_installed_system(app) && (action_has(app, "install") || action_has(app, "deploy"))
    {
        let deploy = !action_has(app, "install") || state.inner.driver.get_untracked() == "docker";
        let label = if deploy {
            t!("apps_ui.deploy")
        } else {
            t!("apps_ui.action_install")
        };
        actions = actions.child(button_primary_state(label, busy, move || {
            open.open_detail(id.clone(), "overview")
        }));
    } else if action_has(app, "enable") {
        actions = actions.child(plan_button(
            state,
            &app.id,
            "enable",
            t!("apps_ui.action_enable").into(),
            true,
            None,
        ));
    }
    actions
}

fn app_card(state: &AppsState, app: &AppSummary) -> View {
    view()
        .flex_1()
        .min_w(px(0.))
        .flex_col()
        .gap(px(10.))
        .p(px(14.))
        .rounded(px(10.))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .hover(|style| style.border_color(move || theme().primary.opacity(0.55)))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(app_heading(state, app, 38.))
                .child(state_badge(app)),
        )
        .child(
            view()
                .w_full()
                .h(px(36.0))
                .overflow_hidden()
                .tooltip(text(app.description.clone()))
                .child(
                    text(app.description.clone())
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(caption(app, state.inner.driver.get()))
                .child(quick_actions(state, app)),
        )
}

fn app_list(state: &AppsState, list: &[&AppSummary], narrow: bool) -> View {
    let mut panel = view()
        .w_full()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden();
    for (index, app) in list.iter().enumerate() {
        let mut row = view()
            .w_full()
            .min_w(px(0.))
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.));
        if index > 0 {
            row = row.border_t_1().border_color(move || theme().border);
        }
        row = if narrow {
            row.flex_col()
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(app_heading(state, app, 30.))
                        .child(state_badge(app)),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(caption(app, state.inner.driver.get()))
                        .child(quick_actions(state, app)),
                )
        } else {
            row.flex_row()
                .items_center()
                .child(
                    view()
                        .w(px(228.))
                        .flex_none()
                        .flex_row()
                        .child(app_heading(state, app, 32.)),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            text(app.description.clone())
                                .text_size(px(12.))
                                .text_color(move || theme().foreground)
                                .truncate(),
                        )
                        .child(
                            text(if app.health.message.is_empty() {
                                app.id.clone()
                            } else {
                                format!("{}  ·  {}", app.id, app.health.message)
                            })
                            .text_size(px(11.))
                            .text_color(move || theme().muted_foreground)
                            .truncate(),
                        ),
                )
                .child(
                    view()
                        .w(px(90.))
                        .flex_none()
                        .items_start()
                        .child(state_badge(app)),
                )
                .child(
                    view()
                        .w(px(128.))
                        .flex_none()
                        .flex_row()
                        .justify_end()
                        .child(quick_actions(state, app)),
                )
        };
        panel = panel.child(row);
    }
    panel
}
