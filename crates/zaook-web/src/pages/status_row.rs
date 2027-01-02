//! 设置页通用状态行：能力状态 + 说明 + 跳转入口，避免重复手写卡片。

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;

use crate::ui::{Tone, button_secondary_state, status_badge};

/// 一行能力状态：标题、状态徽章、说明文字与可选的操作按钮。
pub(super) fn status_row(
    title: String,
    badge: String,
    tone: Tone,
    desc: String,
    action: Option<(String, Rc<dyn Fn()>)>,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .py(px(9.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    text(title)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(status_badge(move || badge.clone(), move || tone)),
        )
        .child(
            text(desc)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            {
                let has_action = action.is_some();
                move || has_action
            },
            move || {
                let action = action.clone();
                if let Some((label, on_press)) = action {
                    view()
                        .flex_row()
                        .items_center()
                        .child(button_secondary_state(label, || false, move || on_press()))
                } else {
                    view()
                }
            },
        ))
}

/// 原生 tabs 的单个标签按钮。
#[allow(dead_code)]
pub(super) fn tab_button(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    nsh_base::tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}
