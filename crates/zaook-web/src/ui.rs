//! zaook 基础 UI 原语：全部基于 NSH shadcn 语义 Token（theme.json），
//! 页面层不直接写颜色字面量，统一由这些函数拼装。

use std::rc::Rc;

use nsh_base::{SelectItem, button, dialog, select, theme};
use nsh_core::element::input;
use nsh_core::prelude::*;

use crate::icons::{Icon, ui_icon};
use crate::ui_layout::{ModuleTab, module_tabs, vertical_tabs};

pub const SIDEBAR_WIDTH: f32 = 232.0;
pub const SIDEBAR_COLLAPSED_WIDTH: f32 = 60.0;
/// 经典面板顶部栏与左侧边栏 Brand 头部统一高度（含底部 1px 分隔线）。
pub const CHROME_TOP_H: f32 = 48.0;
/// 经典面板底部固定状态栏与左侧边栏底部版本栏统一高度（含顶部 1px 分隔线）。
pub const CHROME_BOTTOM_H: f32 = 36.0;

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

/// Small colored status dot.
pub fn tone_dot(tone: impl Fn() -> Tone + Copy + 'static) -> View {
    view()
        .w(px(7.0))
        .h(px(7.0))
        .rounded(px(999.0))
        .bg(move || tone_fg(tone()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// Identity avatar: native fallback initials from `name`, toned by `tone`.
pub fn identity_avatar(name: impl Into<SharedString> + 'static, tone: Tone) -> View {
    let name: SharedString = name.into();
    view().flex_none().child(
        nsh_base::avatar()
            .name(name)
            .size(px(26.0))
            .rounded(px(999.0))
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || tone_fg(tone).opacity(0.14))
            .text_color(move || tone_fg(tone))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM),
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
    nsh_base::toggle()
        .pressed(active)
        .on_change(move |_: &bool| on_press())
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
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.35))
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
        .disabled(disabled)
        .disabled_style(|s| s.opacity(0.35))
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

/// 弹窗宽度：桌面不超过 `width` 且左右至少留 16px；窄屏（<640px）铺满并左右留 8px。
fn modal_width(width: f32) -> f32 {
    let w = window().width.0;
    if w < 640.0 {
        (w - 16.0).max(0.0)
    } else {
        width.min((w - 32.0).max(0.0))
    }
}

/// 弹窗在视口内的最大高度：桌面留 16px 上下边距，窄屏留 8px。
fn modal_viewport_height() -> f32 {
    let pad = if window().width.0 < 640.0 { 16.0 } else { 32.0 };
    (window().height.0 - pad).max(240.0)
}

/// 旧弹窗入口，保留以兼容存量调用方；新代码统一使用 [`modal_frame`]。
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
            .bg(move || theme().foreground.opacity(0.40))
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
                    .w(move || px(modal_width(width)))
                    .max_w_full()
                    .max_h(move || px(modal_viewport_height()))
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().card)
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
    pub badge: Option<(SharedString, Tone)>,
    pub width: f32,
    pub height: Option<f32>,
    /// 正文区去掉默认内边距、行间距与自身滚动，由调用方自行安排滚动。
    pub flush_body: bool,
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
            badge: None,
            width,
            height: None,
            flush_body: false,
            on_close,
            body,
            footer: None,
        }
    }

    /// 正文区去掉默认内边距与滚动，由 [`modal_tabs_frame`] 等复合弹窗自行安排。
    pub fn flush_body(mut self) -> Self {
        self.flush_body = true;
        self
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

    /// 标题行语义色标签；不传时标题行布局与现状一致。
    #[allow(dead_code)]
    pub fn badge(mut self, label: impl Into<SharedString>, tone: Tone) -> Self {
        self.badge = Some((label.into(), tone));
        self
    }

    pub fn footer(mut self, footer: View) -> Self {
        self.footer = Some(footer);
        self
    }
}

/// 标准弹窗组件：统一遮罩、卡片（12px 圆角 + 描边 + 卡片底色）、
/// 固定的头部与底部操作区，以及唯一的正文滚动区。
/// 默认模式整卡 `max_h(视口 − 留白)`，只有正文滚动；指定高度时保持固定高度合同，
/// 正文由调用方安排内部滚动，不嵌套滚动容器。
pub fn modal_frame(frame: ModalFrame) -> impl IntoElement {
    let ModalFrame {
        title,
        subtitle,
        badge,
        width,
        height,
        flush_body,
        on_close,
        body,
        footer,
    } = frame;
    let esc_close = on_close.clone();
    let backdrop_close = on_close.clone();
    let header_close = on_close;
    let close_label = nsh_core::t!("common.close");

    let title_text = text(title.clone())
        .text_size(px(16.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground);
    let mut title_col = view().flex_1().min_w(px(0.0)).flex_col().gap(px(2.0));
    if let Some((label, tone)) = badge {
        title_col = title_col.child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .min_w(px(0.0))
                .child(title_text)
                .child(status_badge(label, move || tone)),
        );
    } else {
        title_col = title_col.child(title_text);
    }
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
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(20.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .child(title_col)
        .child(
            button()
                .w(px(28.0))
                .h(px(28.0))
                .flex_none()
                .rounded(px(7.0))
                .flex_row()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(move || theme().accent))
                .accessibility_label(close_label.clone())
                .on_press(move || header_close())
                .child(
                    text("✕")
                        .text_size(px(14.0))
                        .text_color(move || theme().muted_foreground),
                )
                // 隐藏的无障碍文案：供读屏与现有测试定位同一关闭入口。
                .child(text(close_label).hidden()),
        );

    let content = if flush_body {
        view()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex_1()
            .flex_col()
            .overflow_hidden()
            .child(body)
    } else {
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(10.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(body)
    };
    let card = view()
        .w(move || px(modal_width(width)))
        .max_w_full()
        .flex_col()
        .overflow_hidden()
        .rounded(px(12.0))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(header);
    let mut card = if let Some(height) = height {
        card.h(move || px(height.min(modal_viewport_height())))
            .child(content.flex_1().min_h(px(0.0)).overflow_hidden())
    } else {
        card.max_h(move || px(modal_viewport_height())).child(
            scroll()
                .smooth_wheel(true)
                .w_full()
                .min_w(px(0.0))
                .flex_auto()
                .min_h(px(0.0))
                .child(content),
        )
    };

    if let Some(footer) = footer {
        card = card.child(
            view()
                .w_full()
                .flex_none()
                .flex_row()
                .items_center()
                .justify_end()
                .flex_wrap()
                .gap(px(8.0))
                .px(px(20.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(move || theme().border)
                .child(footer),
        );
    }

    dialog().label(title).on_cancel(move || esc_close()).child(
        view()
            .w_full()
            .h_full()
            .relative()
            .flex_row()
            .items_center()
            .justify_center()
            .bg(move || theme().foreground.opacity(0.40))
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

/// 固定宽高 + 左侧垂直标签栏的通用弹窗配置。
///
/// 用于多页签弹窗（站点编辑、应用详情、任务中心、告警通知、Compose 编辑等）：
/// 切换标签时整窗宽高严格锁定，只有右侧内容区独立滚动；视口宽度 < 640px 时
/// 由 [`modal_tabs_frame`] 自动降级为顶部横向标签（高度仍锁定）。
pub struct ModalTabsFrame<T: 'static> {
    pub title: SharedString,
    pub subtitle: Option<SharedString>,
    pub badge: Option<(SharedString, Tone)>,
    pub width: f32,
    pub height: f32,
    pub nav_width: f32,
    pub on_close: Rc<dyn Fn()>,
    pub tabs: Rc<dyn Fn() -> Vec<ModuleTab<T>>>,
    pub selected: Rc<dyn Fn() -> Option<T>>,
    pub on_select: Rc<dyn Fn(T)>,
    pub panel: View,
    pub nav_header: Option<Rc<dyn Fn() -> View>>,
    pub panel_header: Option<View>,
    pub footer: Option<View>,
}

impl<T: Clone + PartialEq + 'static> ModalTabsFrame<T> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        title: impl Into<SharedString>,
        width: f32,
        height: f32,
        on_close: Rc<dyn Fn()>,
        tabs: impl Fn() -> Vec<ModuleTab<T>> + 'static,
        selected: impl Fn() -> Option<T> + 'static,
        on_select: impl Fn(T) + 'static,
        panel: View,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            badge: None,
            width,
            height,
            nav_width: 164.0,
            on_close,
            tabs: Rc::new(tabs),
            selected: Rc::new(selected),
            on_select: Rc::new(on_select),
            panel,
            nav_header: None,
            panel_header: None,
            footer: None,
        }
    }

    /// 左侧垂直标签栏宽度（默认 164px）。
    pub fn nav_width(mut self, width: f32) -> Self {
        self.nav_width = width;
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn badge(mut self, label: impl Into<SharedString>, tone: Tone) -> Self {
        self.badge = Some((label.into(), tone));
        self
    }

    /// 左侧标签栏顶部的标识区（如应用图标与状态徽章）；窄屏降级时显示在横向标签上方。
    pub fn nav_header(mut self, header: impl Fn() -> View + 'static) -> Self {
        self.nav_header = Some(Rc::new(header));
        self
    }

    /// 右侧面板顶部的固定区（不随面板滚动），如文件切换条与操作反馈。
    pub fn panel_header(mut self, header: View) -> Self {
        self.panel_header = Some(header);
        self
    }

    pub fn footer(mut self, footer: View) -> Self {
        self.footer = Some(footer);
        self
    }
}

/// 固定宽高垂直标签弹窗：复用 [`ModalFrame`] 的遮罩、头部、底部与关闭语义，
/// 正文固定为「左侧垂直标签 + 右侧唯一滚动面板」；<640px 时自动降级为
/// 「顶部横向标签 + 下方固定剩余高度滚动面板」。
pub fn modal_tabs_frame<T>(frame: ModalTabsFrame<T>) -> impl IntoElement
where
    T: Clone + PartialEq + 'static,
{
    let ModalTabsFrame {
        title,
        subtitle,
        badge,
        width,
        height,
        nav_width,
        on_close,
        tabs,
        selected,
        on_select,
        panel,
        nav_header,
        panel_header,
        footer,
    } = frame;

    let panel_ref = element_ref();
    let label = title.clone();

    let make_narrow_bar = {
        let tabs = Rc::clone(&tabs);
        let selected = Rc::clone(&selected);
        let on_select = Rc::clone(&on_select);
        let label = label.clone();
        Rc::new(move || {
            let tabs = Rc::clone(&tabs);
            let selected = Rc::clone(&selected);
            let on_select = Rc::clone(&on_select);
            let label = label.clone();
            dynamic(move || {
                let sel = Rc::clone(&selected);
                let on_sel = Rc::clone(&on_select);
                module_tabs(
                    label.clone(),
                    panel_ref,
                    tabs(),
                    move || sel(),
                    move |next| on_sel(next),
                )
            })
        })
    };

    let make_wide_nav = {
        let tabs = Rc::clone(&tabs);
        let selected = Rc::clone(&selected);
        let on_select = Rc::clone(&on_select);
        let label = label.clone();
        let nav_header = nav_header.clone();
        Rc::new(move || {
            let bar = {
                let tabs = Rc::clone(&tabs);
                let selected = Rc::clone(&selected);
                let on_select = Rc::clone(&on_select);
                let label = label.clone();
                dynamic(move || {
                    let sel = Rc::clone(&selected);
                    let on_sel = Rc::clone(&on_select);
                    vertical_tabs(
                        label.clone(),
                        panel_ref,
                        tabs(),
                        move || sel(),
                        move |next| on_sel(next),
                    )
                })
            };
            let mut col = view()
                .w(px(nav_width))
                .flex_none()
                .h_full()
                .min_h(px(0.0))
                .flex_col();
            if let Some(header) = nav_header.clone() {
                col = col.child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_none()
                        .bg(move || theme().background)
                        .border_r_1()
                        .border_color(move || theme().border)
                        .px(px(10.0))
                        .py(px(10.0))
                        .child(header()),
                );
            }
            col.child(bar)
        })
    };

    let make_narrow_top = {
        let nav_header = nav_header.clone();
        let make_narrow_bar = Rc::clone(&make_narrow_bar);
        Rc::new(move || {
            let mut col = view().w_full().min_w(px(0.0)).flex_none().flex_col();
            if let Some(header) = nav_header.clone() {
                col = col.child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_none()
                        .px(px(12.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(move || theme().border)
                        .child(header()),
                );
            }
            col.child(make_narrow_bar())
        })
    };

    let mut right = view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
        .role(AccessibilityRole::TabPanel)
        .element_ref(&panel_ref);
    if let Some(header) = panel_header {
        right = right.child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_none()
                .px(px(20.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(move || theme().border)
                .child(header),
        );
    }
    right = right.child(
        scroll()
            .smooth_wheel(true)
            .w_full()
            .min_w(px(0.0))
            .flex_1()
            .min_h(px(0.0))
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(20.0))
                    .py(px(16.0))
                    .child(panel),
            ),
    );

    let body = view()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_1()
        .flex_col()
        .child(when(
            move || window().width.0 < 640.0,
            move || make_narrow_top(),
        ))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_1()
                .flex_row()
                .child(when(
                    move || window().width.0 >= 640.0,
                    move || make_wide_nav(),
                ))
                .child(right),
        );

    let mut frame = ModalFrame::new(title, width, on_close, body)
        .height(height)
        .flush_body();
    if let Some(subtitle) = subtitle {
        frame = frame.subtitle(subtitle);
    }
    if let Some((label, tone)) = badge {
        frame = frame.badge(label, tone);
    }
    if let Some(footer) = footer {
        frame = frame.footer(footer);
    }
    modal_frame(frame)
}

/// Semantic tone for the topbar load badge; high CPU/memory pressure surfaces a colored warning.
pub fn metrics_tone(sample: Option<&crate::monitor::Sample>) -> Tone {
    match sample {
        Some(s) => metrics_tone_parts(s.cpu.usage_pct, s.memory.used_bytes, s.memory.total_bytes),
        None => Tone::Muted,
    }
}

fn metrics_tone_parts(cpu: Option<f64>, used: u64, total: u64) -> Tone {
    let cpu = cpu.unwrap_or(0.0);
    let mem_pct = if total > 0 {
        used as f64 / total as f64 * 100.0
    } else {
        0.0
    };
    if cpu >= 85.0 || mem_pct >= 90.0 {
        Tone::Danger
    } else if cpu >= 65.0 || mem_pct >= 75.0 {
        Tone::Warning
    } else {
        Tone::Success
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::element::{Environment, Root};
    use nsh_core::platform::Os;
    use nsh_core::{
        ApproxTextEngine, Core, EventKind, EventPayload, MountItem, NodeId, Size, geometry::Points,
    };
    use std::cell::Cell;

    thread_local! {
        static CLOSES: Cell<u32> = const { Cell::new(0) };
    }

    fn close_count() -> u32 {
        CLOSES.with(|c| c.get())
    }

    fn new_core(width: f32, height: f32) -> Core<ApproxTextEngine> {
        let size = Size::new(Points(width), Points(height));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core
    }

    fn has_text(items: &[MountItem], label: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text == label))
    }

    fn node_for(items: &[MountItem], label: &str) -> NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. }
                    if text.text == label
                        || text
                            .text
                            .split_once('.')
                            .is_some_and(|(_, key)| key == label) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn press(core: &mut Core<ApproxTextEngine>, items: &[MountItem], label: &str) {
        let mut target = node_for(items, label);
        while !core.listens(target, EventKind::Press) {
            target = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == target => Some(*parent),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing press target: {label}"));
        }
        core.component_event(target, EventKind::Press, &EventPayload::None);
        core.commit();
    }

    #[test]
    fn modal_frame_mounts_title_body_footer_and_closes_via_shared_entries() {
        CLOSES.with(|c| c.set(0));
        let mut core = new_core(1366.0, 800.0);
        #[component]
        fn Surface() -> impl IntoElement {
            let on_close: Rc<dyn Fn()> = Rc::new(|| {
                CLOSES.with(|c| c.set(c.get() + 1));
            });
            modal_frame(
                ModalFrame::new(
                    "MODAL TITLE",
                    520.0,
                    on_close,
                    view().child(text("MODAL BODY")),
                )
                .subtitle("MODAL SUBTITLE")
                .footer(view().child(text("MODAL FOOTER"))),
            )
        }
        core.mount_root(&Root::new::<Surface>(|| ()));
        let items = core.commit().unwrap().items;
        for label in [
            "MODAL TITLE",
            "MODAL SUBTITLE",
            "MODAL BODY",
            "MODAL FOOTER",
        ] {
            assert!(has_text(&items, label), "missing {label}");
        }
        let cancel = items
            .iter()
            .find_map(|item| match item {
                MountItem::Events { id, events } if events.contains(EventKind::RequestClose) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("dialog listens to cancel (RequestClose)");
        let backdrop = items
            .iter()
            .find_map(|item| match item {
                MountItem::Frame { id, frame }
                    if frame.size == Size::new(Points(1366.0), Points(800.0))
                        && core.listens(*id, EventKind::Press) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("backdrop press listener");
        assert_eq!(close_count(), 0);
        // Escape / 返回键在 Core 中作为 dialog 的 RequestClose 送达。
        core.component_event(cancel, EventKind::RequestClose, &EventPayload::None);
        core.commit();
        assert_eq!(close_count(), 1);
        core.component_event(backdrop, EventKind::Press, &EventPayload::None);
        core.commit();
        assert_eq!(close_count(), 2);
        press(&mut core, &items, "common.close");
        assert_eq!(close_count(), 3);
    }

    #[test]
    fn modal_frame_renders_on_narrow_and_desktop_viewports() {
        for (width, height, card_width) in [(390.0, 640.0, 374.0), (1366.0, 800.0, 520.0)] {
            CLOSES.with(|c| c.set(0));
            let mut core = new_core(width, height);
            #[component]
            fn Surface() -> impl IntoElement {
                let on_close: Rc<dyn Fn()> = Rc::new(|| {
                    CLOSES.with(|c| c.set(c.get() + 1));
                });
                let body = view()
                    .w_full()
                    .flex_col()
                    .children((0..120).map(|i| text(format!("LINE {i}"))));
                modal_frame(
                    ModalFrame::new("MODAL TITLE", 520.0, on_close, body)
                        .footer(view().child(text("MODAL FOOTER"))),
                )
            }
            core.mount_root(&Root::new::<Surface>(|| ()));
            let items = core.commit().unwrap().items;
            assert!(has_text(&items, "MODAL TITLE"), "{width}x{height}");
            assert!(has_text(&items, "MODAL FOOTER"), "{width}x{height}");
            assert!(
                items.iter().any(|item| matches!(item,
                    MountItem::Frame { frame, .. }
                        if frame.size.width.0 == card_width
                            && frame.size.height.0 <= height - if width < 640.0 { 16.0 } else { 32.0 }
                )),
                "card width {card_width} within viewport at {width}x{height}"
            );
            assert!(
                items.iter().any(|item| matches!(item,
                    MountItem::ScrollContent { id, size }
                        if size.height.0 > core.measure(*id).unwrap().frame.size.height.0
                )),
                "body scrolls at {width}x{height}"
            );
        }
    }

    #[test]
    fn modal_frame_fixed_height_mode_still_renders() {
        CLOSES.with(|c| c.set(0));
        let mut core = new_core(1280.0, 800.0);
        #[component]
        fn Surface() -> impl IntoElement {
            let on_close: Rc<dyn Fn()> = Rc::new(|| {
                CLOSES.with(|c| c.set(c.get() + 1));
            });
            modal_frame(
                ModalFrame::new(
                    "MODAL TITLE",
                    600.0,
                    on_close,
                    view().child(text("MODAL BODY")),
                )
                .height(420.0)
                .footer(view().child(text("MODAL FOOTER"))),
            )
        }
        core.mount_root(&Root::new::<Surface>(|| ()));
        let items = core.commit().unwrap().items;
        assert!(has_text(&items, "MODAL TITLE"));
        assert!(has_text(&items, "MODAL BODY"));
        assert!(has_text(&items, "MODAL FOOTER"));
        assert!(
            items.iter().any(|item| matches!(item,
                MountItem::Frame { frame, .. } if frame.size == Size::new(Points(600.0), Points(420.0))
            )),
            "fixed 600x420 card"
        );
    }

    #[test]
    fn modal_frame_with_badge_renders_title_body_footer_and_close() {
        CLOSES.with(|c| c.set(0));
        let mut core = new_core(1280.0, 800.0);
        #[component]
        fn Surface() -> impl IntoElement {
            let on_close: Rc<dyn Fn()> = Rc::new(|| {
                CLOSES.with(|c| c.set(c.get() + 1));
            });
            modal_frame(
                ModalFrame::new(
                    "MODAL TITLE",
                    520.0,
                    on_close,
                    view().child(text("MODAL BODY")),
                )
                .badge("MODAL BADGE", Tone::Info)
                .footer(view().child(text("MODAL FOOTER"))),
            )
        }
        core.mount_root(&Root::new::<Surface>(|| ()));
        let items = core.commit().unwrap().items;
        for label in ["MODAL TITLE", "MODAL BADGE", "MODAL BODY", "MODAL FOOTER"] {
            assert!(has_text(&items, label), "missing {label}");
        }
        let _close_entry = node_for(&items, "common.close");
        press(&mut core, &items, "common.close");
        assert_eq!(close_count(), 1);
    }

    #[test]
    fn modal_frame_without_badge_renders_title_body_footer_and_close() {
        CLOSES.with(|c| c.set(0));
        let mut core = new_core(1280.0, 800.0);
        #[component]
        fn Surface() -> impl IntoElement {
            let on_close: Rc<dyn Fn()> = Rc::new(|| {
                CLOSES.with(|c| c.set(c.get() + 1));
            });
            modal_frame(
                ModalFrame::new(
                    "MODAL TITLE",
                    520.0,
                    on_close,
                    view().child(text("MODAL BODY")),
                )
                .footer(view().child(text("MODAL FOOTER"))),
            )
        }
        core.mount_root(&Root::new::<Surface>(|| ()));
        let items = core.commit().unwrap().items;
        for label in ["MODAL TITLE", "MODAL BODY", "MODAL FOOTER"] {
            assert!(has_text(&items, label), "missing {label}");
        }
        assert!(!has_text(&items, "MODAL BADGE"));
        let _close_entry = node_for(&items, "common.close");
        press(&mut core, &items, "common.close");
        assert_eq!(close_count(), 1);
    }

    #[test]
    fn metrics_tone_reflects_load() {
        assert_eq!(metrics_tone(None), Tone::Muted);
        assert_eq!(metrics_tone_parts(Some(12.0), 4, 10), Tone::Success);
        assert_eq!(metrics_tone_parts(Some(70.0), 4, 10), Tone::Warning);
        assert_eq!(metrics_tone_parts(Some(10.0), 8, 10), Tone::Warning);
        assert_eq!(metrics_tone_parts(Some(90.0), 4, 10), Tone::Danger);
        assert_eq!(metrics_tone_parts(Some(10.0), 10, 10), Tone::Danger);
    }
}
