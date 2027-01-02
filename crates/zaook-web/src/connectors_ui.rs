//! 连接器目录：按权限展示可用工具、风险分类、审批策略与参数说明。

use nsh_base::{
    button, collapsible, table, table_body, table_cell, table_head, table_header, table_row, theme,
};
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use crate::{
    api_get_authed,
    hub_ui::{
        Connector, Param, Tool, classification_view, copyable_value, muted_text, working_label,
    },
    icons::{Icon, ui_icon},
    ui::{Tone, button_secondary_state, icon_button, mono_font, status_badge, text_field},
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell, td_muted,
        text_tooltip, th, toolbar,
    },
    website_ui::feedback::{chip_group, data_row, head_row, pick_chip},
};

const API: &str = "/api/v1/connectors";

#[derive(Deserialize)]
struct Catalog {
    #[serde(default)]
    items: Vec<Connector>,
}

const CATEGORY_FILTERS: [(&str, &str); 6] = [
    ("ops", "platform6_connectors_cat_ops"),
    ("backup", "platform6_connectors_cat_data"),
    ("apps", "platform6_connectors_cat_apps"),
    ("accounts", "platform6_connectors_cat_accounts"),
    ("mail", "platform6_connectors_cat_comm"),
    ("agents", "platform6_connectors_cat_collab"),
];
const STATUS_FILTERS: [(&str, &str); 3] = [
    ("approval", "platform6_connectors_filter_approval"),
    ("missing", "platform6_connectors_filter_missing"),
    ("write", "platform6_connectors_filter_write"),
];

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    items: Signal<Vec<Connector>>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    error: Signal<Option<SharedString>>,
    expanded: Signal<Vec<String>>,
    expanded_params: Signal<Vec<String>>,
    query: Signal<String>,
    category: Signal<String>,
    tool_filter: Signal<String>,
    request_id: Signal<u64>,
}

impl State {
    fn new() -> Self {
        Self {
            owner: Owner::current(),
            items: signal(Vec::new()),
            loading: signal(true),
            loaded: signal(false),
            error: signal(None),
            expanded: signal(Vec::new()),
            expanded_params: signal(Vec::new()),
            query: signal(String::new()),
            category: signal(String::new()),
            tool_filter: signal(String::new()),
            request_id: signal(0),
        }
    }

    fn refresh(self) {
        let request = self.request_id.get_untracked() + 1;
        self.request_id.set(request);
        self.loading.set(true);
        crate::spawn_root(self.owner, async move {
            let result = api_get_authed::<Catalog>(API).await;
            if self.request_id.get_untracked() != request {
                return;
            }
            match result {
                Ok(catalog) => {
                    self.items.set(catalog.items);
                    self.error.set(None);
                    let query = self.query.get_untracked();
                    if !query.trim().is_empty() {
                        self.expand_query_matches(&query);
                    }
                }
                Err(message) => self.error.set(Some(SharedString::from(message))),
            }
            self.loaded.set(true);
            self.loading.set(false);
        });
    }

    fn toggle(self, id: String) {
        self.expanded.update(|ids| {
            if let Some(index) = ids.iter().position(|value| value == &id) {
                ids.remove(index);
            } else {
                ids.push(id);
            }
        });
    }

    fn toggle_param(self, key: String) {
        self.expanded_params.update(|keys| {
            if let Some(index) = keys.iter().position(|value| value == &key) {
                keys.remove(index);
            } else {
                keys.push(key);
            }
        });
    }

    fn expand_all(self) {
        let ids: Vec<String> = self
            .items
            .with(|items| items.iter().map(|connector| connector.id.clone()).collect());
        self.expanded.set(ids);
    }

    fn collapse_all(self) {
        self.expanded.set(Vec::new());
        self.expanded_params.set(Vec::new());
    }

    fn clear_filters(self) {
        self.query.set(String::new());
        self.category.set(String::new());
        self.tool_filter.set(String::new());
        self.expanded.set(Vec::new());
        self.expanded_params.set(Vec::new());
    }

    fn expand_query_matches(self, query: &str) {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            self.expanded.set(Vec::new());
            return;
        }
        let ids: Vec<String> = self.items.with(|items| {
            items
                .iter()
                .filter(|connector| {
                    connector
                        .tools
                        .iter()
                        .any(|tool| tool_matches_query(tool, &needle))
                })
                .map(|connector| connector.id.clone())
                .collect()
        });
        self.expanded.set(ids);
    }
}

fn connector_category_key(category: &str, id: &str) -> &'static str {
    let raw = category.trim().to_lowercase();
    let id = id.to_lowercase();
    let has = |needles: &[&str]| {
        needles
            .iter()
            .any(|needle| raw.contains(*needle) || id.contains(*needle))
    };
    if has(&["ops", "operation", "运维"]) {
        "ops"
    } else if has(&[
        "backup",
        "data_protection",
        "data-protection",
        "data",
        "数据",
        "备份",
    ]) {
        "backup"
    } else if has(&["app", "应用"]) {
        "apps"
    } else if has(&["account", "账号"]) {
        "accounts"
    } else if has(&["mail", "comm", "邮箱", "通信"]) {
        "mail"
    } else if has(&["agent", "room", "collab", "协作"]) {
        "agents"
    } else {
        ""
    }
}

fn connector_category_label(category: &str, id: &str) -> String {
    match connector_category_key(category, id) {
        "ops" => t!("platform6_connectors_cat_ops"),
        "backup" => t!("platform6_connectors_cat_data"),
        "apps" => t!("platform6_connectors_cat_apps"),
        "accounts" => t!("platform6_connectors_cat_accounts"),
        "mail" => t!("platform6_connectors_cat_comm"),
        "agents" => t!("platform6_connectors_cat_collab"),
        _ => category.trim().to_string(),
    }
}

fn tool_matches_query(tool: &Tool, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    tool.title.to_lowercase().contains(needle)
        || tool.id.to_lowercase().contains(needle)
        || tool.description.to_lowercase().contains(needle)
}

fn tool_matches_status(tool: &Tool, filter: &str) -> bool {
    match filter {
        "approval" => tool.approval != "never",
        "missing" => !tool.available,
        "write" => matches!(tool.classification.as_str(), "write" | "sensitive_write"),
        _ => true,
    }
}

fn filtered_connectors(st: State) -> Vec<Connector> {
    let query = st.query.with(|value| value.trim().to_lowercase());
    let category = st.category.get();
    let status = st.tool_filter.get();
    let has_tool_filter = !query.is_empty() || !status.is_empty();
    st.items.with(|items| {
        items
            .iter()
            .filter_map(|connector| {
                if !category.is_empty()
                    && connector_category_key(&connector.category, &connector.id)
                        != category.as_str()
                {
                    return None;
                }
                let tools: Vec<Tool> = connector
                    .tools
                    .iter()
                    .filter(|tool| {
                        tool_matches_query(tool, &query) && tool_matches_status(tool, &status)
                    })
                    .cloned()
                    .collect();
                if has_tool_filter && tools.is_empty() {
                    return None;
                }
                let mut filtered = connector.clone();
                filtered.tools = tools;
                Some(filtered)
            })
            .collect()
    })
}

fn approval_view(approval: &str) -> (String, Tone) {
    match approval {
        "never" => (t!("platform6_connectors_approval_view_never"), Tone::Muted),
        "ask_first" => (
            t!("platform6_connectors_approval_view_ask_first"),
            Tone::Info,
        ),
        "always" => (
            t!("platform6_connectors_approval_view_always"),
            Tone::Warning,
        ),
        _ => (t!("platform6_connectors_approval_view"), Tone::Muted),
    }
}

fn availability_badge(available: bool) -> View {
    status_badge(
        if available {
            t!("platform6_status_available")
        } else {
            t!("platform6_permission_missing")
        },
        move || {
            if available {
                Tone::Success
            } else {
                Tone::Danger
            }
        },
    )
}

fn param_row(param: &Param) -> View {
    let kind = match param.kind.as_str() {
        "enum" => t!("platform6_connectors_param_row_enum"),
        "string" => t!("platform6_connectors_param_row_string"),
        other => other.to_owned(),
    };
    let requirement = if param.required {
        t!("platform6_connectors_param_row")
    } else {
        t!("platform6_connectors_param_row_2")
    };
    let requirement_tone = if param.required {
        Tone::Warning
    } else {
        Tone::Muted
    };
    let mut badges = action_group().flex_none();
    if !kind.is_empty() {
        badges = badges.child(status_badge(kind, || Tone::Info));
    }
    badges = badges.child(status_badge(requirement, move || requirement_tone));
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(param.name.clone())
                        .font_family(mono_font)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(badges),
        );
    if !param.options.is_empty() {
        body = body.child(
            text(t!(
                "platform6_connectors_param_row_3",
                values = param.options.join(" / ")
            ))
            .w_full()
            .min_w(px(0.0))
            .text_size(px(11.0))
            .line_height(px(17.0))
            .text_color(move || theme().muted_foreground),
        );
    }
    if !param.description.trim().is_empty() {
        body = body.child(
            text(param.description.clone())
                .w_full()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .line_height(px(17.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    body
}

fn availability_dot(available: bool) -> View {
    let label = if available {
        t!("platform6_status_available")
    } else {
        t!("platform6_permission_missing")
    };
    view()
        .w(px(6.0))
        .h(px(6.0))
        .flex_none()
        .rounded(px(999.0))
        .bg(move || {
            if available {
                theme().color("success").unwrap_or(theme().primary)
            } else {
                theme().destructive
            }
        })
        .tooltip(text_tooltip(label))
}

fn tool_row(st: State, tool_key: String, tool: Tool) -> View {
    let (risk_label, risk_tone) = classification_view(&tool.classification);
    let (approval_label, approval_tone) = approval_view(&tool.approval);
    let title = if tool.title.trim().is_empty() {
        tool.id.clone()
    } else {
        tool.title.clone()
    };
    let description = tool.description.trim().to_string();
    let permission = tool.permission.trim().to_string();
    let available = tool.available;
    let params_count = tool.parameters.len();
    let params_open = st
        .expanded_params
        .with(|keys| keys.iter().any(|value| value == &tool_key));
    let toggle_key = tool_key.clone();
    let icon_key = tool_key;
    let params_label = if params_open {
        t!("platform6_connectors_params_hide")
    } else {
        t!("platform6_connectors_params_show", count = params_count)
    };
    let params_icon_open = move || {
        st.expanded_params
            .with(|keys| keys.iter().any(|value| value == &icon_key))
    };
    let params_control = if params_count == 0 {
        td_muted(t!("platform6_connectors_params_empty")).into_element()
    } else {
        button()
            .h(px(30.0))
            .px(px(10.0))
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .rounded(px(6.0))
            .bg(move || theme().background)
            .border_1()
            .border_color(move || theme().border)
            .hover(move |s| s.bg(move || theme().accent))
            .active(|s| s.opacity(0.85))
            .on_press(move || st.toggle_param(toggle_key.clone()))
            .child(dynamic(move || {
                let icon = if params_icon_open() {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                };
                ui_icon(icon, 13.0).text_color(move || theme().muted_foreground)
            }))
            .child(
                text(params_label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .into_element()
    };

    let mut tool_cell = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            text(SharedString::from(title.clone()))
                .w_full()
                .truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground)
                .tooltip(text_tooltip(title)),
        )
        .child(copyable_value(tool.id.clone(), &t!("platform5_tool_id")));
    if !description.is_empty() {
        tool_cell = tool_cell.child(
            view().w_full().min_w(px(0.0)).overflow_hidden().child(
                text(SharedString::from(description.clone()))
                    .w_full()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(move || theme().muted_foreground)
                    .tooltip(text_tooltip(description)),
            ),
        );
    }

    let permission_label = if permission.is_empty() {
        t!("platform6_connectors_params_empty")
    } else {
        permission.clone()
    };
    let mut permission_chip = view()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.35))
        .child(
            text(SharedString::from(permission_label))
                .w_full()
                .truncate()
                .font_family(mono_font)
                .text_size(px(10.5))
                .text_color(move || theme().foreground),
        );
    if !permission.is_empty() {
        permission_chip = permission_chip.tooltip(text_tooltip(permission.clone()));
    }

    let main_row = data_row()
        .items_start()
        .py(px(10.0))
        .child(table_cell().flex_1().min_w(px(196.0)).child(tool_cell))
        .child(
            table_cell()
                .w(px(92.0))
                .flex_none()
                .child(status_badge(risk_label, move || risk_tone)),
        )
        .child(
            table_cell()
                .w(px(100.0))
                .flex_none()
                .child(status_badge(approval_label, move || approval_tone)),
        )
        .child(
            table_cell().w(px(150.0)).flex_none().child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(permission_chip),
                    )
                    .child(availability_dot(available)),
            ),
        )
        .child(
            table_cell()
                .w(px(110.0))
                .flex_none()
                .justify_end()
                .child(params_control),
        );

    let mut rows = view().w_full().min_w(px(0.0)).flex_col().child(main_row);
    if params_open && params_count > 0 {
        rows = rows.child(
            table_row()
                .w_full()
                .min_w(px(0.0))
                .items_start()
                .px(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(move || theme().border)
                .bg(move || theme().muted.opacity(0.25))
                .child(
                    table_cell()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(6.0))
                        .pl(px(12.0))
                        .border_l(px(2.0))
                        .border_color(move || theme().primary.opacity(0.45))
                        .child(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    ui_icon(Icon::ChevronDown, 12.0)
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(
                                    text(t!(
                                        "platform6_connectors_tool_row_2",
                                        count = params_count
                                    ))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().muted_foreground),
                                ),
                        )
                        .children(tool.parameters.iter().map(param_row)),
                ),
        );
    }
    rows
}

fn connector_card(st: State, connector: Connector) -> impl IntoElement {
    let connector_id = connector.id.clone();
    let open_id = connector_id.clone();
    let open = move || {
        st.expanded
            .with(|ids| ids.iter().any(|value| value == &open_id))
    };
    let icon_id = connector_id.clone();
    let header_open = move || {
        st.expanded
            .with(|ids| ids.iter().any(|value| value == &icon_id))
    };
    let toggle_id = connector_id.clone();
    let row_id = connector_id;
    let tools = connector.tools;
    let count = tools.len();
    let available_tools = tools.iter().filter(|tool| tool.available).count();
    let name = if connector.name.trim().is_empty() {
        connector.id.clone()
    } else {
        connector.name.clone()
    };
    let category_label = connector_category_label(&connector.category, &connector.id);
    let description = connector.description.clone();
    let available = connector.available;

    let mut title_row = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            text(SharedString::from(name.clone()))
                .max_w_full()
                .truncate()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground)
                .tooltip(text_tooltip(name)),
        );
    if !category_label.trim().is_empty() {
        title_row = title_row.child(status_badge(category_label, || Tone::Info));
    }
    title_row = title_row.child(availability_badge(available));

    let mut header = button()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(move || theme().card)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.35)))
        .on_press(move || st.toggle(toggle_id.clone()))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(dynamic(move || {
                    let icon = if header_open() {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    };
                    ui_icon(icon, 16.0).text_color(move || theme().muted_foreground)
                }))
                .child(title_row)
                .child(
                    action_group()
                        .flex_none()
                        .child(status_badge(
                            t!("platform6_connectors_tools_count", count = count),
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            t!(
                                "platform6_agents_subpage_summary_7",
                                available = available_tools
                            ),
                            || Tone::Success,
                        )),
                ),
        );
    if !description.trim().is_empty() {
        header = header.child(
            text(SharedString::from(description.clone()))
                .w_full()
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().muted_foreground)
                .tooltip(text_tooltip(description)),
        );
    }

    let mut card = collapsible()
        .open(open)
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .child(header);
    if !tools.is_empty() {
        card = card.content(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .border_t_1()
                .border_color(move || theme().border)
                .child(
                    scroll().horizontal().w_full().min_w(px(0.0)).child(
                        table()
                            .w_full()
                            .min_w(px(720.0))
                            .flex_col()
                            .accessibility_label(t!(
                                "platform6_connectors_connector_card",
                                count = count
                            ))
                            .child(
                                table_header().child(
                                    head_row()
                                        .child(
                                            table_head()
                                                .flex_1()
                                                .min_w(px(196.0))
                                                .child(th(t!("platform6_connectors_col_tool"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(92.0))
                                                .flex_none()
                                                .child(th(t!("platform6_connectors_col_risk"))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(100.0))
                                                .flex_none()
                                                .child(th(t!("platform6_connectors_col_approval"))),
                                        )
                                        .child(
                                            table_head().w(px(150.0)).flex_none().child(th(t!(
                                                "platform6_connectors_col_permission"
                                            ))),
                                        )
                                        .child(
                                            table_head()
                                                .w(px(110.0))
                                                .flex_none()
                                                .justify_end()
                                                .child(th(t!("platform6_connectors_col_params"))),
                                        ),
                                ),
                            )
                            .child(table_body().w_full().min_w(px(0.0)).flex_col().children(
                                tools.into_iter().map(move |tool| {
                                    let key = format!("{row_id}::{}", tool.id);
                                    tool_row(st, key, tool)
                                }),
                            )),
                    ),
                ),
        );
    }
    card
}

fn summary_badges(st: State) -> AnyElement {
    dynamic(move || {
        if !st.loaded.get() {
            return view().child(td_muted(t!("platform6_connectors_summary_badges")));
        }
        let (total, available, tools, approval_count, unavailable_count) = st.items.with(|items| {
            let mut tools = 0;
            let mut approval_count = 0;
            let mut unavailable_count = 0;
            for tool in items.iter().flat_map(|connector| &connector.tools) {
                tools += 1;
                approval_count += usize::from(tool.approval != "never");
                unavailable_count += usize::from(!tool.available);
            }
            let available = items.iter().filter(|connector| connector.available).count();
            (
                items.len(),
                available,
                tools,
                approval_count,
                unavailable_count,
            )
        });
        view()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(
                t!("platform6_connectors_summary_badges_2", total = total),
                || Tone::Info,
            ))
            .child(status_badge(
                t!("platform6_connectors_tools_count", count = tools),
                || Tone::Info,
            ))
            .child(status_badge(
                t!("platform6_agents_subpage_summary_7", available = available),
                || Tone::Success,
            ))
            .child(status_badge(
                t!(
                    "platform6_connectors_summary_badges_3",
                    approval_count = approval_count
                ),
                || Tone::Warning,
            ))
            .child(status_badge(
                t!(
                    "platform6_connectors_summary_badges_4",
                    unavailable_count = unavailable_count
                ),
                || Tone::Danger,
            ))
    })
}

fn filter_group(label: String, chips: impl IntoElement) -> View {
    view()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(
            text(label)
                .flex_none()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(chips)
}

fn filter_bar(st: State) -> View {
    let clear_disabled = move || {
        st.query.with(|value| value.trim().is_empty())
            && st.category.with(String::is_empty)
            && st.tool_filter.with(String::is_empty)
    };
    let category_chips = chip_group().children(
        std::iter::once(("", "platform6_connectors_filter_all"))
            .chain(CATEGORY_FILTERS)
            .map(|(value, key)| {
                pick_chip(
                    t!(key),
                    move || st.category.with(|current| current.as_str() == value),
                    move || st.category.set(value.to_string()),
                )
            }),
    );
    let status_chips = chip_group().children(
        std::iter::once(("", "platform6_connectors_filter_all"))
            .chain(STATUS_FILTERS)
            .map(|(value, key)| {
                pick_chip(
                    t!(key),
                    move || st.tool_filter.with(|current| current.as_str() == value),
                    move || st.tool_filter.set(value.to_string()),
                )
            }),
    );
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(view().flex_1().min_w(px(180.0)).child(text_field(
                    t!("platform6_connectors_filter_search"),
                    st.query,
                    move |value| {
                        st.query.set(value.clone());
                        st.expand_query_matches(&value);
                    },
                )))
                .child(button_secondary_state(
                    t!("platform6_connectors_clear_filters"),
                    clear_disabled,
                    move || st.clear_filters(),
                )),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(filter_group(t!("terminal_ui.category"), category_chips))
                .child(
                    filter_group(t!("network_ui.filter_state"), status_chips)
                        .pl(px(10.0))
                        .border_l(px(1.0))
                        .border_color(move || theme().border),
                ),
        )
}

fn content(st: State) -> AnyElement {
    if !st.loaded.get() {
        return loading_state(t!("platform6_connectors_summary_badges")).into_element();
    }
    if st.items.with(Vec::is_empty) {
        if st.error.get().is_some() {
            return view().into_element();
        }
        return empty_state(
            t!("platform6_connectors_content"),
            Some(t!("platform6_connectors_content_2")),
            Some(
                button_secondary_state(
                    working_label(t!("platform6_connectors_content_3"), move || {
                        st.loading.get()
                    }),
                    move || st.loading.get(),
                    move || st.refresh(),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    let items = filtered_connectors(st);
    if items.is_empty() {
        return empty_state(
            t!("platform6_connectors_filter_empty"),
            Some(t!("platform6_connectors_filter_empty_desc")),
            Some(
                button_secondary_state(
                    t!("platform6_connectors_clear_filters"),
                    || false,
                    move || st.clear_filters(),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .children(
            items
                .into_iter()
                .map(|connector| connector_card(st, connector)),
        )
        .into_element()
}

pub(crate) fn page(_wide: Memo<bool>) -> impl IntoElement {
    let st = State::new();
    st.refresh();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            summary_badges(st),
            action_group()
                .flex_none()
                .child(button_secondary_state(
                    t!("platform6_connectors_expand_all"),
                    move || st.loading.get() || st.items.with(Vec::is_empty),
                    move || st.expand_all(),
                ))
                .child(button_secondary_state(
                    t!("platform6_connectors_collapse_all"),
                    move || {
                        st.loading.get()
                            || st.items.with(Vec::is_empty)
                            || (st.expanded.with(Vec::is_empty)
                                && st.expanded_params.with(Vec::is_empty))
                    },
                    move || st.collapse_all(),
                ))
                .child(
                    icon_button(
                        Icon::Refresh,
                        t!("platform6_connectors_page"),
                        || false,
                        move || st.loading.get(),
                        move || st.refresh(),
                    )
                    .disabled(move || st.loading.get())
                    .tooltip(text_tooltip(t!("platform6_connectors_page"))),
                ),
        ))
        .child(filter_bar(st))
        .child(muted_text(t!("platform6_connectors_page_2")))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(when(
            move || st.loaded.get() && st.loading.get(),
            || loading_state(t!("platform6_connectors_summary_badges")),
        ))
        .child(dynamic(move || content(st)));
    page_shell(body)
}
