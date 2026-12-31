use std::rc::Rc;

use nsh_base::{TooltipElement, theme};
use nsh_core::{
    element::{ClipboardWrite, set_clipboard_text},
    prelude::*,
    t,
};

use crate::{
    icons::Icon,
    ui::{Tone, button_danger, button_danger_outline, icon_button, inline_alert},
    ui_layout::text_tooltip,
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
