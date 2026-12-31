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

fn approval_view(approval: &str) -> (&'static str, Tone) {
    match approval {
        "never" => ("无需审批", Tone::Muted),
        "ask_first" => ("首次审批", Tone::Info),
        "always" => ("每次审批", Tone::Warning),
        _ => ("未知策略", Tone::Muted),
    }
}

fn availability_badge(available: bool) -> View {
    status_badge(
        if available { "可用" } else { "权限不足" },
        move || {
            if available {
                Tone::Success
            } else {
                Tone::Warning
            }
        },
    )
}

fn stat_tile(label: &'static str, value: usize) -> View {
    view()
        .flex_1()
        .min_w(px(110.0))
        .flex_col()
        .gap(px(2.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(
            text(value.to_string())
                .text_size(px(18.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
}

fn param_row(param: &Param) -> View {
    let kind = match param.kind.as_str() {
        "enum" => "枚举",
        "string" => "文本",
        "" => "",
        other => other,
    };
    let requirement = if param.required { "必填" } else { "可选" };
    let requirement_tone = if param.required {
        Tone::Warning
    } else {
        Tone::Muted
    };
    let mut badges = action_group();
    if !kind.is_empty() {
        badges = badges.child(status_badge(kind.to_string(), || Tone::Info));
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
            text(format!("可选值：{}", param.options.join(" / ")))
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
                    text("所需权限")
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(tool.permission.clone())
                        .max_w_full()
                        .truncate()
                        .font_family(mono_font)
                        .text_size(px(11.0))
                        .text_color(move || theme().foreground)
                        .tooltip(text(tool.permission.clone())),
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
                    text(format!("参数（{}）", tool.parameters.len()))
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
                        .child(td_muted(format!("{count} 个工具")))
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
                                    "收起工具".to_string()
                                } else {
                                    format!("展开工具（{count}）")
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
            return view().child(td_muted("正在读取连接器目录…"));
        }
        let items = st.items.get();
        let total = items.len();
        let available = items.iter().filter(|connector| connector.available).count();
        let approval_count = items
            .iter()
            .flat_map(|connector| connector.tools.iter())
            .filter(|tool| tool.approval != "never")
            .count();
        let unavailable_count = items
            .iter()
            .flat_map(|connector| connector.tools.iter())
            .filter(|tool| !tool.available)
            .count();
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(format!("连接器 {total}"), || Tone::Info))
            .child(status_badge(format!("可用 {available}"), || {
                Tone::Success
            }))
            .child(status_badge(format!("需审批 {approval_count}"), || {
                Tone::Warning
            }))
            .child(status_badge(
                format!("无权限 {unavailable_count}"),
                || Tone::Danger,
            ))
    })
}

fn content(st: State, wide: Memo<bool>) -> AnyElement {
    if !st.loaded.get() {
        return loading_state("正在读取连接器目录…").into_element();
    }
    let items = st.items.get();
    if items.is_empty() && st.error.get().is_some() {
        return view().into_element();
    }
    if items.is_empty() {
        return empty_state(
            "暂无连接器目录",
            Some("请确认当前账号拥有 bots.read 权限，然后刷新重试。".into()),
            Some(
                button_secondary_state(
                    working_label("刷新目录", move || st.loading.get()),
                    move || st.loading.get(),
                    move || st.refresh(),
                )
                .into_element(),
            ),
        )
        .into_element();
    }
    let connector_count = items.len();
    let tool_count: usize = items.iter().map(|connector| connector.tools.len()).sum();
    let approval_count: usize = items
        .iter()
        .flat_map(|connector| connector.tools.iter())
        .filter(|tool| tool.approval != "never")
        .count();
    let unavailable_count: usize = items
        .iter()
        .flat_map(|connector| connector.tools.iter())
        .filter(|tool| !tool.available)
        .count();
    let cards: Vec<View> = items
        .into_iter()
        .map(|connector| connector_card(st, connector, wide))
        .collect();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_stretch()
                .gap(px(8.0))
                .child(stat_tile("连接器数", connector_count))
                .child(stat_tile("工具数", tool_count))
                .child(stat_tile("需审批工具数", approval_count))
                .child(stat_tile("无权限数量", unavailable_count)),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .children(cards),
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
                    "刷新连接器目录".into(),
                    || false,
                    move || st.loading.get(),
                    move || st.refresh(),
                )
                .disabled(move || st.loading.get())
                .tooltip(text_tooltip("刷新连接器目录")),
            ),
        ))
        .child(muted_text(
            "按当前账号权限展示连接器与工具；展开可查看参数、风险分类与审批策略。",
        ))
        .child(dynamic(move || st.error.get().map(error_state)))
        .child(when(
            move || st.loaded.get() && st.loading.get(),
            || loading_state("正在读取连接器目录…"),
        ))
        .child(dynamic(move || content(st, wide)));
    page_shell(body)
}
