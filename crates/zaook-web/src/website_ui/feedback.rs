use std::rc::Rc;

use nsh_base::{
    TableRowElement, ToggleElement, ToggleGroupElement, TooltipElement, table_row, theme, toggle,
    toggle_group,
};
use nsh_core::{
    element::{ClipboardWrite, set_clipboard_text},
    prelude::*,
    t,
};

use crate::{
    icons::Icon,
    ui::{Tone, button_danger, button_danger_outline, icon_button, inline_alert},
    ui_layout::{TABLE_HEAD_H, TABLE_ROW_H, text_tooltip},
};

pub(crate) fn with_tip(content: impl IntoElement, tip: String) -> View {
    view()
        .min_w(px(0.0))
        .max_w_full()
        .child(
            view()
                .min_w(px(0.0))
                .max_w_full()
                .overflow_hidden()
                .child(content),
        )
        .tooltip(
            view()
                .max_w(px(420.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().card)
                .child(
                    text(tip)
                        .text_size(px(11.5))
                        .text_color(move || theme().foreground),
                ),
        )
}

/// 图标按钮的悬停提示，复用全站统一的提示气泡样式。
pub(crate) fn tip(label: String) -> TooltipElement {
    text_tooltip(SharedString::from(label))
}
pub(crate) fn copyable(content: impl IntoElement, label: String, value: String) -> View {
    if value.is_empty() {
        return view().min_w(px(0.0)).child(content);
    }
    let content = with_tip(content, value.clone());
    let label = t!("infra5_copy_value", label = label);
    let busy = signal(false);
    let feedback = signal(None::<(String, Tone)>);
    view()
        .min_w(px(0.0))
        .max_w_full()
        .flex_col()
        .child(
            view()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(view().flex_1().min_w(px(0.0)).child(content))
                .child(
                    icon_button(
                        Icon::Copy,
                        label.clone(),
                        || false,
                        move || busy.get(),
                        move || {
                            busy.set(true);
                            feedback.set(Some((t!("infra5_copying"), Tone::Info)));
                            let answer = set_clipboard_text(value.clone());
                            spawn(async move {
                                let (message, tone) = match answer.await {
                                    ClipboardWrite::Written => (t!("infra5_copied"), Tone::Success),
                                    ClipboardWrite::Failed => {
                                        (t!("infra5_copy_failed"), Tone::Danger)
                                    }
                                    ClipboardWrite::Requested => {
                                        (t!("infra5_copy_requested"), Tone::Info)
                                    }
                                };
                                feedback.set(Some((message, tone)));
                                busy.set(false);
                            });
                        },
                    )
                    .disabled(move || busy.get())
                    .busy(move || busy.get())
                    .tooltip(tip(label)),
                ),
        )
        .child(view().min_w(px(0.0)).child(dynamic(move || {
            feedback
                .get()
                .map(|(message, tone)| inline_alert(message, move || tone))
        })))
}

/// 原生 `ToggleGroup` 的横向芯片条：筛选、开关选项共用同一套布局。
pub(crate) fn chip_group() -> ToggleGroupElement {
    toggle_group()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
}

/// 单个开关芯片：外观沿用全站 chip，按下态、键盘与读屏语义由原生 `Toggle` 提供。
pub(crate) fn toggle_chip(
    label: String,
    pressed: impl Fn() -> bool + Clone + 'static,
    on_change: impl Fn(bool) + 'static,
) -> ToggleElement {
    let border_active = pressed.clone();
    let background_active = pressed.clone();
    let text_active = pressed.clone();
    toggle()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if border_active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if background_active() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .pressed(pressed)
        .accessibility_label(Some(SharedString::from(label.clone())))
        .on_change(move |next: &bool| on_change(*next))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if text_active() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

/// 单选芯片：只在按下时写入选中值，再按一次不会取消选择。
pub(crate) fn pick_chip(
    label: String,
    active: impl Fn() -> bool + Clone + 'static,
    on_pick: impl Fn() + 'static,
) -> ToggleElement {
    toggle_chip(label, active, move |checked| {
        if checked {
            on_pick();
        }
    })
}

/// 原生 `TableRow` 上色的表头行：34px 高，底色与表体区分。
pub(crate) fn head_row() -> TableRowElement {
    table_row()
        .w_full()
        .min_w(px(0.0))
        .h(px(TABLE_HEAD_H))
        .flex_none()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
}

/// 原生 `TableRow` 上色的数据行：高度、分隔线与悬停沿用全站表行。
pub(crate) fn data_row() -> TableRowElement {
    table_row()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(TABLE_ROW_H))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
}

pub(crate) fn danger_confirm(
    label: impl Fn() -> String + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> AnyElement {
    // The solid button helper has no disabled prop. Keep a real disabled
    // button in its place while the action is unavailable.
    let press = Rc::new(press);
    dynamic(move || {
        let label = label();
        let press = press.clone();
        if disabled() {
            button_danger_outline(label, || true, move || press()).into_element()
        } else {
            button_danger(label, move || {
                if !disabled() {
                    press();
                }
            })
            .into_element()
        }
    })
}
