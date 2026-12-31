//! 连接器目录：按权限展示可用工具、风险分类、审批策略与参数说明。

use nsh_base::theme;
use nsh_core::{prelude::*, t};
use serde::Deserialize;

use crate::{
    api_get_authed,
    hub_ui::{
        Connector, Param, Tool, classification_view, copyable_value, muted_text, working_label,
    },
    icons::Icon,
    ui::{Tone, button_secondary_state, icon_button, mono_font, status_badge},
    ui_layout::{
        SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell, td_muted,
        text_tooltip, toolbar,
    },
};

const API: &str = "/api/v1/connectors";

#[derive(Deserialize)]
struct Catalog {
    #[serde(default)]
    items: Vec<Connector>,
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    items: Signal<Vec<Connector>>,
    loading: Signal<bool>,
    loaded: Signal<bool>,
    error: Signal<Option<SharedString>>,
    expanded: Signal<Vec<String>>,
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
    let mut badges = action_group();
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

fn tool_row(tool: &Tool, last: bool) -> View {
    let (risk_label, risk_tone) = classification_view(&tool.classification);
    let (approval_label, approval_tone) = approval_view(&tool.approval);
    let badges = action_group()
        .child(status_badge(risk_label, move || risk_tone))
        .child(status_badge(approval_label, move || approval_tone))
        .child(availability_badge(tool.available));
    let title = if tool.title.trim().is_empty() {
        tool.id.clone()
    } else {
        tool.title.clone()
    };
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(title.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground)
                        .tooltip(text(title)),
                )
                .child(copyable_value(tool.id.clone(), &t!("platform5_tool_id"))),
        )
        .child(badges);
    if !tool.description.trim().is_empty() {
        body = body.child(
            text(tool.description.clone())
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().foreground),
        );
    }
    if !tool.permission.trim().is_empty() {
        body = body.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(t!("platform6_connectors_tool_row"))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    status_badge(tool.permission.clone(), || Tone::Info)
                        .max_w_full()
                        .tooltip(text_tooltip(tool.permission.clone())),
                ),
        );
    }
    if !tool.parameters.is_empty() {
        body = body.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text(t!(
                        "platform6_connectors_tool_row_2",
                        count = tool.parameters.len()
                    ))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().muted_foreground),
                )
                .children(tool.parameters.iter().map(param_row)),
        );
    }
    let mut row = view()
        .w_full()
        .min_w(px(0.0))
        .px(px(12.0))
        .py(px(10.0))
        .child(body);
    if !last {
        row = row.border_b_1().border_color(move || theme().border);
    }
    row
}

fn connector_card(st: State, connector: Connector, wide: Memo<bool>) -> View {
    let tools = connector.tools;
    let count = tools.len();
    let toggle_label_id = connector.id.clone();
    let toggle_press_id = connector.id.clone();
    let body_id = connector.id.clone();
    let name = if connector.name.trim().is_empty() {
        connector.id.clone()
    } else {
        connector.name.clone()
    };
    let category = connector.category.clone();
    let description = connector.description.clone();
    let available = connector.available;

    let mut title_row = view()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            text(name.clone())
                .max_w_full()
                .truncate()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground)
                .tooltip(text(name)),
        );
    if !category.trim().is_empty() {
        title_row = title_row.child(status_badge(category, || Tone::Info));
    }
    title_row = title_row.child(availability_badge(available));

    let mut header = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(title_row)
                .child(
                    action_group()
                        .child(td_muted(t!(
                            "platform6_connectors_connector_card",
                            count = count
                        )))
                        .child(dynamic(move || {
                            if wide.get() {
                                return None;
                            }
                            let open = st
                                .expanded
                                .with(|ids| ids.iter().any(|value| value == &toggle_label_id));
                            let press_id = toggle_press_id.clone();
                            Some(view().flex_none().child(button_secondary_state(
                                if open {
                                    t!("platform6_connectors_connector_card_2")
                                } else {
                                    t!("platform6_connectors_connector_card_3", count = count)
                                },
                                || false,
                                move || st.toggle(press_id.clone()),
                            )))
                        })),
                ),
        );
    if !description.trim().is_empty() {
        header = header.child(
            text(description)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(move || theme().muted_foreground),
        );
    }

    let tools_body = dynamic(move || {
        let open = wide.get()
            || st
                .expanded
                .with(|ids| ids.iter().any(|value| value == &body_id));
        if !open || tools.is_empty() {
            return None;
        }
        Some(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .border_t_1()
                .border_color(move || theme().border)
                .children(
                    tools
                        .iter()
                        .enumerate()
                        .map(|(index, tool)| tool_row(tool, index + 1 == count)),
                ),
        )
    });

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .child(header)
        .child(tools_body)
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
            .w_full()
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

fn content(st: State, wide: Memo<bool>) -> AnyElement {
    if !st.loaded.get() {
        return loading_state(t!("platform6_connectors_summary_badges")).into_element();
    }
    let items = st.items.get();
    if items.is_empty() && st.error.get().is_some() {
        return view().into_element();
    }
    if items.is_empty() {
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
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .children(
            items
                .into_iter()
                .map(|connector| connector_card(st, connector, wide)),
        )
        .into_element()
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let st = State::new();
    st.refresh();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            summary_badges(st),
            action_group().child(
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
        .child(muted_text(t!("platform6_connectors_page_2")))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(when(
            move || st.loaded.get() && st.loading.get(),
            || loading_state(t!("platform6_connectors_summary_badges")),
        ))
        .child(dynamic(move || content(st, wide)));
    page_shell(body)
}
