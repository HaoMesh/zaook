//! zaook 基础 UI 原语：全部基于 NSH shadcn 语义 Token（theme.json），
//! 页面层不直接写颜色字面量，统一由这些函数拼装。

use std::rc::Rc;

use nsh_base::{SelectItem, button, dialog, select, theme};
use nsh_core::element::input;
use nsh_core::prelude::*;

use crate::icons::{Icon, ui_icon};

pub const SIDEBAR_WIDTH: f32 = 232.0;
pub const SIDEBAR_COLLAPSED_WIDTH: f32 = 60.0;

const FALLBACK_MONO: &str = "Consolas, 'Cascadia Mono', 'JetBrains Mono', 'SFMono-Regular', Menlo, Monaco, 'Liberation Mono', 'Courier New', monospace";

pub(crate) fn mono_font() -> SharedString {
    theme()
        .font_mono
        .clone()
        .unwrap_or_else(|| SharedString::from(FALLBACK_MONO))
}

/// A shadcn-style card surface.
pub fn card() -> View {
    view()
        .flex_col()
        .min_w(px(0.0))
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(8.0))
        .bg(move || theme().card)
        .border_1()
        .border_color(move || theme().border)
}

/// Card heading row: title on the left, optional trailing content appended by caller.
#[allow(dead_code)]
pub fn card_header(title: String) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .min_w(px(0.0))
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(title)
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
}

#[allow(dead_code)]
pub fn card_subtitle(subtitle: String) -> View {
    view().child(
        text(subtitle)
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
    )
}

pub fn section_label(label: String, collapsed: Signal<bool>) -> View {
    view()
        .h(move || px(if collapsed.get() { 0.0 } else { 30.0 }))
        .mt(px(6.0))
        .overflow_hidden()
        .px(px(12.0))
        .flex_row()
        .items_center()
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}

/// Sidebar navigation item: icon + label when expanded, icon only when collapsed.
pub fn nav_item(
    label: String,
    item_icon: crate::icons::Icon,
    active: impl Fn() -> bool + Copy + 'static,
    collapsed: Signal<bool>,
    on_press: impl Fn() + 'static,
) -> View {
    let long = label.clone();

    let text_color = move || {
        if active() {
            theme().sidebar_accent_foreground
        } else {
            theme().sidebar_foreground
        }
    };
    let icon_color = move || {
        if active() {
            theme().sidebar_primary
        } else {
            theme().sidebar_foreground
        }
    };

    view().px(px(8.0)).child(
        button()
            .w_full()
            .h(px(36.0))
            .relative()
            .px(px(10.0))
            .flex_row()
            .items_center()
            .rounded(px(8.0))
            .bg(move || {
                if active() {
                    theme().sidebar_accent
                } else {
                    theme().sidebar_accent.opacity(0.0)
                }
            })
            .hover(move |s| s.bg(move || theme().sidebar_accent.opacity(0.55)))
            .active(|s| s.opacity(0.85))
            .on_press(on_press)
            .child(when(active, move || {
                view()
                    .absolute()
                    .left(px(0.0))
                    .top(px(7.0))
                    .bottom(px(7.0))
                    .w(px(3.0))
                    .rounded_full()
                    .bg(move || theme().sidebar_primary)
            }))
            .child(when(
                move || collapsed.get(),
                move || {
                    let c = icon_color;
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .child(crate::icons::icon(item_icon).text_color(c))
                },
            ))
            .child(when(
                move || !collapsed.get(),
                move || {
                    let l = long.clone();
                    let c = text_color;
                    let ic = icon_color;
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(crate::icons::icon(item_icon).text_color(ic))
                        .child(
                            text(move || l.clone())
                                .text_size(px(13.0))
                                .font_weight(if active() {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(c),
                        )
                },
            )),
    )
}

/// Small colored status dot.
pub fn tone_dot(tone: impl Fn() -> Tone + Copy + 'static) -> View {
    view()
        .w(px(7.0))
        .h(px(7.0))
        .rounded(px(999.0))
        .bg(move || tone_fg(tone()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Tone {
    Success,
    Warning,
    Danger,
    Info,
    Muted,
}

pub fn tone_fg(tone: Tone) -> AdaptiveColor {
    match tone {
        Tone::Success => theme().color("success").unwrap_or(theme().primary),
        Tone::Warning => theme().color("warning").unwrap_or(theme().primary),
        Tone::Danger => theme().destructive,
        Tone::Info => theme().color("info").unwrap_or(theme().primary),
        Tone::Muted => theme().muted_foreground,
    }
}

/// Inline status badge: a small dot plus text, no heavy pill background.
pub fn status_badge(
    label: impl IntoReactive<SharedString>,
    tone: impl Fn() -> Tone + Copy + 'static,
) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(move || match tone() {
            Tone::Muted => theme().muted,
            _ => tone_fg(tone()).opacity(0.14),
        })
        .child(tone_dot(tone))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || tone_fg(tone())),
        )
}

/// Primary action button.
#[allow(dead_code)]
pub fn button_primary(label: String, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().primary)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.8))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

/// Secondary / outlined button.
pub fn button_secondary(label: String, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
}

/// One row of label/value pairs (label muted on the left, value on the right).
pub fn kv_row(label: String, value: impl IntoReactive<SharedString> + 'static) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            text(label)
                .flex_none()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .min_w(px(0.0))
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
}

/// Selectable theme option tile.
pub fn theme_option(
    title: String,
    desc: String,
    active: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    view().flex_1().min_w(px(0.0)).child(
        button()
            .w_full()
            .flex_col()
            .items_start()
            .gap(px(4.0))
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(8.0))
            .bg(move || {
                if active() {
                    theme().accent
                } else {
                    theme().background
                }
            })
            .border_1()
            .border_color(move || {
                if active() {
                    theme().primary
                } else {
                    theme().border
                }
            })
            .hover(move |s| s.bg(move || theme().accent))
            .on_press(on_press)
            .child(
                text(title)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(
                text(desc)
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            ),
    )
}

/// Empty-state placeholder for modules to be implemented in later phases.
pub fn placeholder(
    title: String,
    subtitle: String,
    phase: String,
    hint: String,
) -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .px(px(24.0))
        .py(px(48.0))
        .child(
            view()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(move || theme().muted)
                .child(
                    text(phase)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            text(title)
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(subtitle)
                .text_size(px(13.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(hint)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

// ---------------------------------------------------------------------------
// 表单与状态控件（阶段 2）
// ---------------------------------------------------------------------------

/// Text input with the shared field styling; `value` is controlled by the
/// caller's signal and edits are reported through `on_change`.
pub fn text_field(
    placeholder: String,
    value: Signal<String>,
    on_change: impl Fn(String) + 'static,
) -> Input {
    styled_input(input())
        .value(value)
        .placeholder(placeholder)
        .auto_correct(false)
        .on_change(move |text: &str| on_change(text.to_string()))
}

/// Controlled drop-down with the same height and outline as a text field.
pub fn choice_field(
    label: String,
    value: Signal<String>,
    items: Vec<SelectItem>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_select: impl Fn(String) + 'static,
) -> View {
    let titles = items.clone();
    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .child(crate::ui_layout::td(move || {
            value.with(|v| {
                titles
                    .iter()
                    .find(|item| item.value.as_ref() == v.as_str())
                    .map(|item| item.title.clone())
                    .unwrap_or_else(|| v.clone().into())
            })
        }))
        .child(ui_icon(Icon::ChevronDown, 15.0).text_color(move || theme().muted_foreground));
    field_group(
        label.clone(),
        select()
            .w_full()
            .accessibility_label(label)
            .items(items)
            .trigger(trigger)
            .app_class("disabled:opacity-50")
            .popup_class("rounded-md border border-border bg-card p-1")
            .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
            .disabled(disabled)
            .value(move || value.get())
            .on_change(move |selected: &Option<SharedString>| {
                if let Some(selected) = selected {
                    let next = selected.to_string();
                    value.set(next.clone());
                    on_select(next);
                }
            }),
        None,
    )
}
/// Password input: a [`text_field`] whose text is masked.
pub fn password_field(
    placeholder: String,
    value: Signal<String>,
    on_change: impl Fn(String) + 'static,
) -> Input {
    text_field(placeholder, value, on_change).masked(true)
}

fn styled_input(input: Input) -> Input {
    input
        .h(px(32.0))
        .w_full()
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || theme().input)
        .text_size(px(13.0))
        .text_color(move || theme().foreground)
        .focus(move |s| s.border_color(move || theme().ring))
}

/// Label + control + optional hint, laid out as one form field.
pub fn field_group(label: String, control: impl IntoElement, hint: Option<String>) -> View {
    let mut col = view()
        .w_full()
        .flex_col()
        .gap(px(5.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(control);
    if let Some(hint) = hint {
        col = col.child(
            text(hint)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    col
}

fn destructive_foreground() -> AdaptiveColor {
    theme()
        .color("destructive-foreground")
        .unwrap_or_else(|| theme().background)
}

/// Solid destructive action button.
pub fn button_danger(
    label: impl IntoReactive<SharedString> + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(move || theme().destructive)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.8))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(destructive_foreground),
        )
}

/// Outlined destructive action button, for inline row actions and logout.
pub fn button_danger_outline(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || theme().destructive.opacity(0.45))
        .hover(move |s| s.bg(move || theme().destructive.opacity(0.08)))
        .active(|s| s.opacity(0.85))
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.5))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().destructive),
        )
}

/// Primary action button with reactive label and disabled state.
pub fn button_primary_state(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().primary)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.8))
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.5))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

/// Secondary / outlined button with reactive label and disabled state.
pub fn button_secondary_state(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.5))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
}

/// Inline alert strip: `Tone::Danger` for errors, `Tone::Success` for notices.
pub fn inline_alert(
    message: impl IntoReactive<SharedString>,
    tone: impl Fn() -> Tone + Copy + 'static,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .bg(move || tone_fg(tone()).opacity(0.10))
        .border_1()
        .border_color(move || tone_fg(tone()).opacity(0.35))
        .child(
            text(message)
                .max_w_full()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || tone_fg(tone())),
        )
}

/// Pill-shaped filter chip used by list toolbars.
pub fn filter_chip(
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(move || {
            if active() {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.opacity(0.9))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

// ---------------------------------------------------------------------------
// 共享图标按钮与模态层（文件、终端、Docker、模块等页面共用）
// ---------------------------------------------------------------------------

/// 28×28 纯图标按钮：`active` 高亮主色，`disabled` 降透明度，`danger` 使用危险色。
pub fn icon_button_core(
    icon: Icon,
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    danger: bool,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .w(px(28.0))
        .h(px(28.0))
        .flex_none()
        .rounded(px(7.0))
        .flex_row()
        .items_center()
        .justify_center()
        .opacity(move || if disabled() { 0.35_f32 } else { 1.0_f32 })
        .bg(move || {
            if active() {
                theme().primary.opacity(0.14)
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .accessibility_label(label)
        .on_press(move || {
            if !disabled() {
                press();
            }
        })
        .child(ui_icon(icon, 16.0).text_color(move || {
            if danger {
                theme().destructive
            } else if active() {
                theme().primary
            } else {
                theme().foreground
            }
        }))
}

pub fn icon_button(
    icon: Icon,
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    icon_button_core(icon, label, active, disabled, false, press)
}

pub fn icon_button_danger(
    icon: Icon,
    label: String,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    icon_button_core(icon, label, || false, disabled, true, press)
}

/// 图标 + 文字按钮（如文件页「新建文件夹」）。
pub fn label_button(
    icon: Icon,
    label: String,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .h(px(28.0))
        .flex_none()
        .rounded(px(7.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(9.0))
        .opacity(move || if disabled() { 0.35_f32 } else { 1.0_f32 })
        .bg(move || theme().background)
        .hover(|s| s.bg(move || theme().accent))
        .accessibility_label(label.clone())
        .on_press(move || {
            if !disabled() {
                press();
            }
        })
        .child(ui_icon(icon, 15.0).text_color(move || theme().foreground))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

/// 统一弹窗几何与关闭规则：
/// - 遮罩 `foreground @ 0.32`，内容居中；
/// - 宽度按调用方给定宽度与视口宽度取小（左右至少 16px 留白）；
/// - 高度随内容自适应，最大为视口高度 - 32px（四周至少 16px 留白），超出时由内容区内部滚动；
/// - Esc、点击遮罩、头部「关闭」、底部关闭 / 取消全部走同一个 `cancel` 入口。
pub fn modal(width: f32, content: View, cancel: impl Fn() + 'static) -> impl IntoElement {
    let cancel = Rc::new(cancel);
    let on_cancel = cancel.clone();
    let on_backdrop = cancel.clone();
    dialog().on_cancel(move || on_cancel()).child(
        view()
            .w_full()
            .h_full()
            .relative()
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || theme().foreground.opacity(0.32))
            .child(
                view()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .w_full()
                    .h_full()
                    .on_press(move || on_backdrop()),
            )
            .child(
                view()
                    .w(move || px(width.min((window().width.0 - 32.0).max(0.0))))
                    .max_w_full()
                    .max_h(move || px((window().height.0 - 32.0).max(240.0)))
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(10.0))
                    .child(
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .flex_1()
                            .flex_col()
                            .overflow_hidden()
                            .child(content),
                    ),
            ),
    )
}

/// 标准弹窗外框配置。所有业务弹窗（应用 / 插件 / 进程 / 监控 / 模块等）
/// 统一使用 [`modal_frame`]，只提供标题、正文与底部操作区。
pub struct ModalFrame {
    pub title: SharedString,
    pub subtitle: Option<SharedString>,
    pub width: f32,
    pub height: Option<f32>,
    pub on_close: Rc<dyn Fn()>,
    pub body: View,
    pub footer: Option<View>,
}

impl ModalFrame {
    pub fn new(
        title: impl Into<SharedString>,
        width: f32,
        on_close: Rc<dyn Fn()>,
        body: View,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            width,
            height: None,
            on_close,
            body,
            footer: None,
        }
    }

    /// 固定卡片高度，正文由调用方自行安排滚动区域。
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn footer(mut self, footer: View) -> Self {
        self.footer = Some(footer);
        self
    }
}

/// 标准弹窗组件：统一遮罩、卡片（10px 圆角 + 描边 + 卡片底色）、
/// 头部（标题 / 副标题 + 关闭）、正文与可选的底部操作区。
/// 默认随内容增高并滚动正文；指定高度时只分配剩余空间，不嵌套滚动容器。
pub fn modal_frame(frame: ModalFrame) -> impl IntoElement {
    let ModalFrame {
        title,
        subtitle,
        width,
        height,
        on_close,
        body,
        footer,
    } = frame;
    let esc_close = on_close.clone();
    let backdrop_close = on_close.clone();
    let header_close = on_close;

    let mut title_col = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(2.0))
        .child(
            text(title)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        );
    if let Some(subtitle) = subtitle
        && !subtitle.is_empty()
    {
        title_col = title_col.child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    }

    let header = view()
        .w_full()
        .when(height.is_some(), |v| v.flex_none())
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(title_col)
        .child(button_secondary_state(
            SharedString::from(nsh_core::t!("common.close")),
            || false,
            move || header_close(),
        ));

    let content = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .px(px(16.0))
        .py(px(14.0))
        .child(body);
    let card = view()
        .w(move || px(width.min((window().width.0 - 32.0).max(0.0))))
        .max_w_full()
        .flex_col()
        .overflow_hidden()
        .rounded(px(10.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(header);
    let mut card = if let Some(height) = height {
        card.h(move || px(height.min(window().height.0 - 32.0).max(240.0)))
            .child(content.flex_1().min_h(px(0.0)).overflow_hidden())
    } else {
        card.max_h(move || px((window().height.0 - 32.0).max(240.0)))
            .child(
                scroll()
                    .w_full()
                    .min_w(px(0.0))
                    .max_h(move || px((window().height.0 - 152.0).max(120.0)))
                    .child(content),
            )
    };

    if let Some(footer) = footer {
        card = card.child(
            view()
                .w_full()
                .when(height.is_some(), |v| v.flex_none())
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .px(px(16.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(move || theme().border)
                .child(footer),
        );
    }

    dialog().on_cancel(move || esc_close()).child(
        view()
            .w_full()
            .h_full()
            .relative()
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || theme().foreground.opacity(0.32))
            .child(
                view()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .w_full()
                    .h_full()
                    .on_press(move || backdrop_close()),
            )
            .child(card),
    )
}
