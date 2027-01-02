//! 全站统一布局原语（页面骨架、分栏、表格、空态、分页）。
//!
//! 规范正文见 `docs/ui-spec.md`。页面层只允许通过这些原语拼装骨架，
//! 不再逐页手写页头、工具栏、表格行、留白与 `max_w`。
//! 所有颜色来自 `theme()` 语义 Token，不写颜色字面量。

use std::cell::RefCell;
use std::rc::Rc;

use nsh_base::{
    ToolbarElement, ToolbarGroupElement, TooltipElement, button, tab, tabs, theme,
    toolbar as native_toolbar, toolbar_group as native_toolbar_group, tooltip,
};
use nsh_core::{AccessibilityCurrent, geometry::Axis, prelude::*};

use crate::icons::Icon;
use crate::ui::{Tone, icon_button, inline_alert, status_badge, tone_dot, tone_fg};

thread_local! {
    /// 当前正在渲染的页面标题/副标题，由 [`with_page_heading`] 设置、[`page_shell`] 消费。
    static PAGE_HEADING: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// 渲染某个页面期间提供页面标题/副标题，供 [`page_shell`] 输出到内容区顶部。
/// 页面标题属于页面内容，不再放进固定顶栏。
pub(crate) fn with_page_heading<R>(title: String, subtitle: String, f: impl FnOnce() -> R) -> R {
    let prev = PAGE_HEADING.with(|slot| slot.borrow_mut().replace((title, subtitle)));
    let out = f();
    PAGE_HEADING.with(|slot| *slot.borrow_mut() = prev);
    out
}

fn take_page_heading() -> Option<(String, String)> {
    PAGE_HEADING.with(|slot| slot.borrow_mut().take())
}

/// Supplement a visible value without putting essential actions behind a pointer.
pub(crate) fn info_hover(trigger: impl IntoElement, body: impl IntoElement) -> impl IntoElement {
    nsh_base::hover_card()
        .open_delay(0.0)
        .close_delay(0.0)
        .margin(px(10.0))
        .offset(px(4.0))
        .trigger(trigger)
        .child(
            view()
                .w(move || px((window().width.0 - 24.0).clamp(0.0, 288.0)))
                .min_w(px(0.0))
                .p(px(12.0))
                .rounded(px(10.0))
                .shadow_lg()
                .bg(move || theme().popover)
                .border_1()
                .border_color(move || theme().border)
                .child(body),
        )
}

/// 长名称 / 长路径的悬停提示气泡：截断文本仍可查看完整标题。
pub fn text_tooltip(label: impl IntoReactive<SharedString> + 'static) -> TooltipElement {
    tooltip().child(
        view()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(move || theme().card)
            .border_1()
            .border_color(move || theme().border)
            .shadow_md()
            .child(
                text(label)
                    .max_w(move || px((window().width.0 - 32.0).clamp(0.0, 280.0)))
                    .text_size(px(11.5))
                    .text_color(move || theme().foreground),
            ),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyStatus {
    Idle,
    Writing,
    Done(ClipboardWrite),
}

#[derive(Clone, Copy)]
pub(crate) struct CopyAction {
    status: Signal<CopyStatus>,
    owner: Owner,
}

impl CopyAction {
    pub(crate) fn new() -> Self {
        Self {
            status: signal(CopyStatus::Idle),
            owner: Owner::current(),
        }
    }

    pub(crate) fn button(
        self,
        label: String,
        value: impl Fn() -> Option<String> + 'static,
    ) -> impl IntoElement {
        let state = self.status;
        let writing = move || state.get() == CopyStatus::Writing;
        icon_button(
            Icon::Copy,
            label.clone(),
            || false,
            writing,
            move || {
                let Some(value) = value().filter(|text| !text.is_empty()) else {
                    state.set(CopyStatus::Done(ClipboardWrite::Failed));
                    return;
                };
                state.set(CopyStatus::Writing);
                let write = set_clipboard_text(value);
                self.owner.run(move || {
                    spawn(async move {
                        state.set(CopyStatus::Done(write.await));
                    });
                });
            },
        )
        .disabled(writing)
        .busy(writing)
        .tooltip(text_tooltip(label))
    }

    pub(crate) fn feedback(self) -> impl IntoElement {
        if let Some(toasts) = use_context::<crate::command_ui::ToastState>() {
            let status = self.status;
            effect(move || {
                let (message, tone) = match status.get() {
                    CopyStatus::Done(ClipboardWrite::Written) => {
                        (nsh_core::t!("chrome5_copied"), Tone::Success)
                    }
                    CopyStatus::Done(ClipboardWrite::Requested) => {
                        (nsh_core::t!("chrome5_copy_requested"), Tone::Success)
                    }
                    CopyStatus::Done(ClipboardWrite::Failed) => {
                        (nsh_core::t!("chrome5_copy_failed"), Tone::Danger)
                    }
                    _ => return,
                };
                status.set(CopyStatus::Idle);
                toasts.push(message, tone);
            });
        }
        view()
    }
}

fn page_heading(title: String, subtitle: String) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            text(title)
                .text_size(px(TITLE_SIZE))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(subtitle)
                .text_size(px(SUBTITLE_SIZE))
                .text_color(move || theme().muted_foreground),
        )
}

// ---------------------------------------------------------------------------
// Design Tokens（与 docs/ui-spec.md 一一对应）
// ---------------------------------------------------------------------------

/// 页面内容区左右内边距。
pub const PAGE_PAD_X: f32 = 16.0;
/// 页面内容区上下内边距。
pub const PAGE_PAD_Y: f32 = 14.0;
/// 页面区块之间的垂直间距。
pub const PAGE_GAP: f32 = 14.0;
/// 同一区块内元素间距。
pub const SECTION_GAP: f32 = 12.0;
/// 页头标题字号。
pub const TITLE_SIZE: f32 = 18.0;
/// 页头副标题字号。
pub const SUBTITLE_SIZE: f32 = 12.0;
/// 正文 / 表格数据字号。
pub const BODY_SIZE: f32 = 12.0;
/// 表头 / 辅助说明字号。
pub const CAPTION_SIZE: f32 = 11.0;
/// 面板 / 表格圆角。
pub const PANEL_RADIUS: f32 = 8.0;
/// 标准控件高度（按钮 / 输入框）。
pub const CONTROL_H: f32 = 30.0;
/// 表格表头高度。
pub const TABLE_HEAD_H: f32 = 34.0;
/// 表格数据行最小高度。
pub const TABLE_ROW_H: f32 = 44.0;
/// 左侧分栏导航默认宽度。
#[allow(dead_code)]
pub const SIDE_NAV_W: f32 = 208.0;
/// 模块二级 Tab 栏高度（含底部 1px 分隔线）。
pub const MODULE_TABS_H: f32 = 36.0;

// ---------------------------------------------------------------------------
// 页面骨架
// ---------------------------------------------------------------------------

/// 页面根容器：占满父级剩余高度，内容区整体滚动，宽度始终填满视口。
pub fn page_shell(body: impl IntoElement) -> View {
    let content = match take_page_heading() {
        Some((title, subtitle)) => view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(PAGE_GAP))
            .px(px(PAGE_PAD_X))
            .py(px(PAGE_PAD_Y))
            .child(page_heading(title, subtitle))
            .child(body),
        None => page_body(body),
    };
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
        .child(
            scroll()
                .smooth_wheel(true)
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(content),
        )
}

/// 页面内容列：默认全宽自适应；主题配置选择「定宽」时居中限制最大宽度。
pub fn page_body(body: impl IntoElement) -> View {
    let inner = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(PAGE_GAP))
        .px(px(PAGE_PAD_X))
        .py(px(PAGE_PAD_Y))
        .child(body);
    match crate::pages::theme_settings::container_max_width() {
        Some(max) => view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .items_center()
            .child(inner.max_w(px(max))),
        None => inner,
    }
}

/// 主题配置中的侧边栏宽度（默认与 [`SIDE_NAV_W`] 一致）。
pub fn side_nav_width() -> f32 {
    crate::pages::theme_settings::side_nav_width()
}

/// 主题配置中的面板圆角（默认与 [`PANEL_RADIUS`] 一致）。
pub fn panel_radius() -> f32 {
    crate::pages::theme_settings::panel_radius()
}

/// 标准页头：左侧标题 + 副标题，右侧操作区（用 [`action_group`] 组织按钮）。
#[allow(dead_code)]
pub fn page_header(
    title: impl IntoReactive<SharedString> + 'static,
    subtitle: impl IntoReactive<SharedString> + 'static,
    actions: impl IntoElement,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            view()
                .flex_col()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(title)
                        .text_size(px(TITLE_SIZE))
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(subtitle)
                        .text_size(px(SUBTITLE_SIZE))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(actions)
}

/// 页头 / 工具栏右侧操作组：横向排列、可换行、6px 间距。
pub fn action_group() -> View {
    view()
        .min_w(px(0.0))
        .max_w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
}

/// 工具栏行：原生 Toolbar 的键盘导航与语义，左侧搜索 / 筛选，右侧刷新 / 操作。
pub fn toolbar(left: impl IntoElement, right: impl IntoElement) -> ToolbarElement {
    native_toolbar()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(left)
        .child(right)
}

/// 横向排列的一组筛选芯片 / 按钮，原生 ToolbarGroup 语义。
pub fn chip_group() -> ToolbarGroupElement {
    native_toolbar_group()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
}

/// 表单栅格：横向排列、自动换行，字段自动分列、窄屏堆叠（字段请用 [`form_cell`] 包裹）。
pub fn form_grid() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap(px(12.0))
}

/// 表单栅格单元：自适应宽度，最小 240px。
pub fn form_cell(control: impl IntoElement) -> View {
    view().flex_1().min_w(px(240.0)).child(control)
}

// ---------------------------------------------------------------------------
// 分组面板
// ---------------------------------------------------------------------------

/// 轻量分组面板：标题 + 可选说明 + 内容。
/// 仅用于设置分区、详情区块这类独立语义单元；列表与表格不套面板。
#[allow(dead_code)]
pub fn section(
    title: impl IntoReactive<SharedString> + 'static,
    desc: Option<String>,
    children: impl IntoElement,
) -> View {
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(panel_radius()))
        .bg(move || theme().card)
        .border_1()
        .border_color(move || theme().border)
        .child(
            text(title)
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        );
    if let Some(desc) = desc
        && !desc.is_empty()
    {
        panel = panel.child(
            text(SharedString::from(desc))
                .text_size(px(SUBTITLE_SIZE))
                .text_color(move || theme().muted_foreground),
        );
    }
    panel.child(children)
}

// ---------------------------------------------------------------------------
// 左右分栏（设置 / 详情类页面）
// ---------------------------------------------------------------------------

/// 左右分栏：左侧固定宽导航栏（自带右边框与独立滚动），右侧内容区填满剩余宽度。
pub fn split_layout(sidebar_w: f32, sidebar: View, content: View) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_row()
        .overflow_hidden()
        .child(
            view()
                .w(px(sidebar_w))
                .h_full()
                .flex_none()
                .min_h(px(0.0))
                .overflow_hidden()
                .flex_col()
                .border_r_1()
                .border_color(move || theme().border)
                .bg(move || theme().card)
                .child(
                    scroll()
                        .smooth_wheel(true)
                        .flex_1()
                        .w_full()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_col()
                                .gap(px(2.0))
                                .p(px(8.0))
                                .child(sidebar),
                        ),
                ),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .flex_col()
                .child(content),
        )
}

/// 分栏右侧的滚动内容区（全宽、统一内边距）。
pub fn split_content(body: impl IntoElement) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_col()
        .overflow_hidden()
        .child(
            scroll()
                .smooth_wheel(true)
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(SECTION_GAP))
                        .px(px(PAGE_PAD_X))
                        .py(px(PAGE_PAD_Y))
                        .child(body),
                ),
        )
}

/// 左侧导航分组标题。
#[allow(dead_code)]
pub fn side_nav_label(label: impl IntoReactive<SharedString> + 'static) -> View {
    view().w_full().px(px(10.0)).pt(px(10.0)).pb(px(6.0)).child(
        text(label)
            .text_size(px(CAPTION_SIZE))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
    )
}

// ---------------------------------------------------------------------------
// 二级 Tab 栏与分组侧栏
// ---------------------------------------------------------------------------

/// 模块二级 Tab 项（配合 [`module_tabs`] 使用）。
pub struct ModuleTab<T> {
    value: T,
    label: Reactive<SharedString>,
    badge: Option<Reactive<usize>>,
    badge_tone: Tone,
}

impl<T> ModuleTab<T> {
    /// 创建一个标签项：值用于选中比较与回调，标签支持响应式文本。
    pub fn new(value: T, label: impl IntoReactive<SharedString> + 'static) -> Self {
        Self {
            value,
            label: label.into_reactive(),
            badge: None,
            badge_tone: Tone::Muted,
        }
    }

    /// 尾部计数角标（为 0 时隐藏），支持响应式计数。
    #[allow(dead_code)]
    pub fn badge(mut self, count: impl IntoReactive<usize> + 'static) -> Self {
        self.badge = Some(count.into_reactive());
        self
    }

    /// 计数角标的语义色：`Warning` / `Danger` 会额外显示状态圆点。
    #[allow(dead_code)]
    pub fn badge_tone(mut self, tone: Tone) -> Self {
        self.badge_tone = tone;
        self
    }
}

/// 统一的 36px 底线型二级 Tab 栏。
///
/// 基于原生 `tabs()` / `tab()`：支持键盘方向键、Home/End 与选中指示条；
/// 容器单行横向滚动、不折行；每个标签通过 `accessibility_controls` 绑定到
/// `panel`（调用方需将面板设为 `AccessibilityRole::TabPanel` 并挂同一 `ElementRef`）。
pub fn module_tabs<T>(
    accessibility_label: impl IntoReactive<SharedString> + 'static,
    panel: ElementRef,
    items: impl IntoIterator<Item = ModuleTab<T>>,
    selected: impl Fn() -> Option<T> + 'static,
    on_select: impl Fn(T) + 'static,
) -> View
where
    T: Clone + PartialEq + 'static,
{
    let accessibility_label = accessibility_label.into_reactive();
    let selected: Rc<dyn Fn() -> Option<T>> = Rc::new(selected);
    let on_select: Rc<dyn Fn(T)> = Rc::new(on_select);

    let mut list = tabs()
        .orientation(Some(Axis::Horizontal))
        .accessibility_label(move || Some(accessibility_label.get()))
        .relative()
        .flex_row()
        .items_center()
        .flex_none()
        .h_full()
        .indicator_style(|s| {
            s.bottom(px(0.0))
                .h(px(2.0))
                .rounded(px(1.0))
                .bg(move || theme().primary)
        });

    for item in items {
        let ModuleTab {
            value,
            label,
            badge,
            badge_tone,
        } = item;
        let is_selected = {
            let selected = Rc::clone(&selected);
            let value = value.clone();
            Rc::new(move || selected().as_ref() == Some(&value))
        };
        let state = Rc::clone(&is_selected);
        let weight = Rc::clone(&is_selected);
        let color = Rc::clone(&is_selected);
        let on_press = Rc::clone(&on_select);

        let mut tab_item = tab()
            .selected(move || state())
            .accessibility_controls(Some(panel))
            .on_press(move |_: &()| on_press(value.clone()))
            .h_full()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .hover(move |s| s.bg(move || theme().accent.opacity(0.35)))
            .child(
                text(label)
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .style_with(move |s| {
                        s.font_weight(if weight() {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                    })
                    .text_color(move || {
                        if color() {
                            theme().foreground
                        } else {
                            theme().muted_foreground
                        }
                    })
                    .hover(move |s| s.text_color(move || theme().foreground)),
            );

        if let Some(badge) = badge {
            let badge_check = badge.clone();
            tab_item = tab_item.child(when(
                move || badge_check.get() > 0,
                move || {
                    let count = badge.clone();
                    let dot = matches!(badge_tone, Tone::Warning | Tone::Danger);
                    view()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(when(dot, move || {
                            view()
                                .w(px(5.0))
                                .h(px(5.0))
                                .rounded(px(999.0))
                                .bg(move || tone_fg(badge_tone))
                        }))
                        .child(
                            text(move || count.get().to_string())
                                .font_family(crate::ui::mono_font)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().muted_foreground),
                        )
                },
            ));
        }
        list = list.child(tab_item);
    }

    view()
        .w_full()
        .min_w(px(0.0))
        .h(px(MODULE_TABS_H))
        .flex_none()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .border_b_1()
        .border_color(move || theme().border)
        .child(
            scroll()
                .horizontal()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .child(list),
        )
}

/// 垂直标签栏（弹窗左侧导航）。
///
/// 与 [`module_tabs`] 共享同一 [`ModuleTab`] 项模型与样式 Token：基于原生
/// `tabs()` 竖排方向，支持上下方向键、Home / End 与 `accessibility_controls`
/// 面板绑定。选中项左侧为主色指示条 + `accent` 底色 + 主色 Semibold 文本；
/// 容器自身是唯一滚动区，高度由父级 `flex_1().min_h(0)` 约束。
pub fn vertical_tabs<T>(
    accessibility_label: impl IntoReactive<SharedString> + 'static,
    panel: ElementRef,
    items: impl IntoIterator<Item = ModuleTab<T>>,
    selected: impl Fn() -> Option<T> + 'static,
    on_select: impl Fn(T) + 'static,
) -> View
where
    T: Clone + PartialEq + 'static,
{
    let accessibility_label = accessibility_label.into_reactive();
    let selected: Rc<dyn Fn() -> Option<T>> = Rc::new(selected);
    let on_select: Rc<dyn Fn(T)> = Rc::new(on_select);

    let mut list = tabs()
        .orientation(Some(Axis::Vertical))
        .accessibility_label(move || Some(accessibility_label.get()))
        .relative()
        .flex_col()
        .items_center()
        .w_full()
        .min_w(px(0.0))
        .gap(px(2.0))
        .indicator_style(|s| {
            s.left(px(0.0))
                .w(px(3.0))
                .rounded(px(999.0))
                .bg(move || theme().primary)
        });

    for item in items {
        let ModuleTab {
            value,
            label,
            badge,
            badge_tone,
        } = item;
        let is_selected = {
            let selected = Rc::clone(&selected);
            let value = value.clone();
            Rc::new(move || selected().as_ref() == Some(&value))
        };
        let state = Rc::clone(&is_selected);
        let weight = Rc::clone(&is_selected);
        let color = Rc::clone(&is_selected);
        let bg = Rc::clone(&is_selected);
        let on_press = Rc::clone(&on_select);

        let mut tab_item = tab()
            .selected(move || state())
            .accessibility_controls(Some(panel))
            .on_press(move |_: &()| on_press(value.clone()))
            .w_full()
            .min_w(px(0.0))
            .h(px(34.0))
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .bg(move || {
                if bg() {
                    theme().accent
                } else {
                    theme().accent.opacity(0.0)
                }
            })
            .hover(move |s| s.bg(move || theme().accent.opacity(0.6)))
            .child(
                text(label)
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .style_with(move |s| {
                        s.font_weight(if weight() {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                    })
                    .text_color(move || {
                        if color() {
                            theme().primary
                        } else {
                            theme().muted_foreground
                        }
                    })
                    .hover(move |s| s.text_color(move || theme().foreground)),
            );

        if let Some(badge) = badge {
            let badge_check = badge.clone();
            tab_item = tab_item.child(when(
                move || badge_check.get() > 0,
                move || {
                    let count = badge.clone();
                    let dot = matches!(badge_tone, Tone::Warning | Tone::Danger);
                    view()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(when(dot, move || {
                            view()
                                .w(px(5.0))
                                .h(px(5.0))
                                .rounded(px(999.0))
                                .bg(move || tone_fg(badge_tone))
                        }))
                        .child(
                            text(move || count.get().to_string())
                                .font_family(crate::ui::mono_font)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().muted_foreground),
                        )
                },
            ));
        }
        list = list.child(tab_item);
    }

    view()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_1()
        .flex_col()
        .bg(move || theme().background)
        .border_r_1()
        .border_color(move || theme().border)
        .child(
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
                        .p(px(8.0))
                        .child(list),
                ),
        )
}

/// 分组侧栏项（配合 [`grouped_side_nav`] 使用）。
pub struct SideNavEntry<T> {
    value: T,
    label: Reactive<SharedString>,
    badge: Option<Reactive<usize>>,
    badge_tone: Tone,
}

impl<T> SideNavEntry<T> {
    /// 创建一个侧栏导航项。
    pub fn new(value: T, label: impl IntoReactive<SharedString> + 'static) -> Self {
        Self {
            value,
            label: label.into_reactive(),
            badge: None,
            badge_tone: Tone::Info,
        }
    }

    /// 尾部计数徽章（为 0 时隐藏），支持响应式计数。
    #[allow(dead_code)]
    pub fn badge(mut self, count: impl IntoReactive<usize> + 'static) -> Self {
        self.badge = Some(count.into_reactive());
        self
    }

    /// 计数徽章的语义色（默认 `Info`，待办提醒可用 `Warning`）。
    #[allow(dead_code)]
    pub fn badge_tone(mut self, tone: Tone) -> Self {
        self.badge_tone = tone;
        self
    }
}

/// 分组侧栏（如设置页的 4 组导航）：标题分组 + 选中高亮 + 可选计数徽章。
pub struct SideNavGroup<T> {
    label: Reactive<SharedString>,
    items: Vec<SideNavEntry<T>>,
}

impl<T> SideNavGroup<T> {
    /// 创建一个带标题的分组；空分组不会渲染。
    pub fn new(
        label: impl IntoReactive<SharedString> + 'static,
        items: impl IntoIterator<Item = SideNavEntry<T>>,
    ) -> Self {
        Self {
            label: label.into_reactive(),
            items: items.into_iter().collect(),
        }
    }
}

/// 分组侧栏原语：按组渲染 `side_nav_label` 与导航项，点击回调选中值。
pub fn grouped_side_nav<T>(
    groups: impl IntoIterator<Item = SideNavGroup<T>>,
    active: impl Fn() -> Option<T> + 'static,
    on_select: impl Fn(T) + 'static,
) -> View
where
    T: Clone + PartialEq + 'static,
{
    let active: Rc<dyn Fn() -> Option<T>> = Rc::new(active);
    let on_select: Rc<dyn Fn(T)> = Rc::new(on_select);
    let mut nav = view().w_full().min_w(px(0.0)).flex_col().gap(px(2.0));

    for group in groups {
        if group.items.is_empty() {
            continue;
        }
        let mut section = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(2.0))
            .child(side_nav_label(group.label));

        for entry in group.items {
            let SideNavEntry {
                value,
                label,
                badge,
                badge_tone,
            } = entry;
            let is_active = {
                let active = Rc::clone(&active);
                let value = value.clone();
                Rc::new(move || active().as_ref() == Some(&value))
            };
            let bg_active = Rc::clone(&is_active);
            let text_active = Rc::clone(&is_active);
            let bar_active = Rc::clone(&is_active);
            let a11y_active = Rc::clone(&is_active);
            let on_press = Rc::clone(&on_select);

            let mut item_button = button()
                .w_full()
                .h(px(32.0))
                .relative()
                .px(px(10.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .rounded(px(6.0))
                .bg(move || {
                    if bg_active() {
                        tone_fg(Tone::Info).opacity(0.10)
                    } else {
                        theme().accent.opacity(0.0)
                    }
                })
                .hover(move |s| s.bg(move || tone_fg(Tone::Info).opacity(0.08)))
                .accessibility_state(move || AccessibilityState {
                    current: a11y_active().then_some(AccessibilityCurrent::Page),
                    ..Default::default()
                })
                .on_press(move || on_press(value.clone()))
                .child(when(
                    move || bar_active(),
                    move || {
                        view()
                            .absolute()
                            .left(px(0.0))
                            .top(px(6.0))
                            .bottom(px(6.0))
                            .w(px(2.0))
                            .rounded_full()
                            .bg(move || tone_fg(Tone::Info))
                    },
                ))
                .child(
                    text(label)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if text_active() {
                                tone_fg(Tone::Info)
                            } else {
                                theme().muted_foreground
                            }
                        }),
                );

            if let Some(badge) = badge {
                let badge_check = badge.clone();
                item_button = item_button.child(when(
                    move || badge_check.get() > 0,
                    move || {
                        let count = badge.clone();
                        view()
                            .flex_none()
                            .min_w(px(18.0))
                            .h(px(18.0))
                            .px(px(5.0))
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .rounded(px(999.0))
                            .bg(move || tone_fg(badge_tone).opacity(0.14))
                            .child(
                                text(move || count.get().to_string())
                                    .font_family(crate::ui::mono_font)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || tone_fg(badge_tone)),
                            )
                    },
                ));
            }

            section = section.child(item_button);
        }
        nav = nav.child(section);
    }
    nav
}

// ---------------------------------------------------------------------------
// 数据表格
// ---------------------------------------------------------------------------

/// 表格容器：描边 + 圆角 + 卡片底；行之间用 1px 分隔线，不逐行套卡片。
pub fn table_panel() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .rounded(px(panel_radius()))
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
}

/// 表头行：34px 高，背景用页面底色与表体区分。
pub fn table_head() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .h(px(TABLE_HEAD_H))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
}

/// 数据行：最小 44px 高，hover 高亮，底部 1px 分隔线。
pub fn table_row() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(TABLE_ROW_H))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
}

/// 表头单元格文字。
pub fn th(label: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    text(label)
        .text_size(px(CAPTION_SIZE))
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
        .max_w_full()
        .truncate()
}

/// 数据单元格文字（主色，单行截断）。
pub fn td(value: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    text(value)
        .text_size(px(BODY_SIZE))
        .text_color(move || theme().foreground)
        .max_w_full()
        .truncate()
}

/// 日志等需要等宽对齐的表格数据。
pub fn td_mono(value: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    text(value)
        .font_family(crate::ui::mono_font)
        .text_size(px(BODY_SIZE))
        .text_color(move || theme().foreground)
        .max_w_full()
        .truncate()
}

/// 数据单元格文字（次要色，单行截断）。
pub fn td_muted(value: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    text(value)
        .text_size(px(BODY_SIZE))
        .text_color(move || theme().muted_foreground)
        .max_w_full()
        .truncate()
}

// ---------------------------------------------------------------------------
// 状态占位：空态 / 加载态 / 错误态
// ---------------------------------------------------------------------------

/// 空态：居中标题 + 可选说明 + 可选操作按钮。
pub fn empty_state(
    title: impl IntoReactive<SharedString> + 'static,
    desc: Option<String>,
    action: Option<AnyElement>,
) -> View {
    let mut col = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .px(px(20.0))
        .py(px(36.0))
        .child(
            view()
                .w(px(34.0))
                .h(px(34.0))
                .flex_none()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(999.0))
                .bg(move || theme().muted)
                .child(tone_dot(|| Tone::Muted)),
        )
        .child(
            text(title)
                .max_w_full()
                .text_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        );
    if let Some(desc) = desc
        && !desc.is_empty()
    {
        col = col.child(
            text(SharedString::from(desc))
                .w_full()
                .max_w(px(420.0))
                .text_center()
                .text_size(px(SUBTITLE_SIZE))
                .text_color(move || theme().muted_foreground),
        );
    }
    if let Some(action) = action {
        col = col.child(view().mt(px(6.0)).child(action));
    }
    col
}

/// 加载态：语义化进行中标签。
pub fn loading_state(label: impl IntoReactive<SharedString> + 'static) -> View {
    view()
        .role(AccessibilityRole::Status)
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_center()
        .py(px(30.0))
        .child(status_badge(label, || Tone::Info))
}

/// 错误态：语义标签 + 危险色提示条。
pub fn error_state(message: impl IntoReactive<SharedString> + 'static) -> View {
    view()
        .role(AccessibilityRole::Alert)
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(6.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .child(status_badge(nsh_core::t!("chrome2_error"), || Tone::Danger)),
        )
        .child(inline_alert(message, || Tone::Danger))
}

// ---------------------------------------------------------------------------
// 分页条
// ---------------------------------------------------------------------------

/// 分页条：左侧统计文字，右侧分页控件（每页条数 / 上一页 / 页码 / 下一页）。
pub fn pagination_bar(summary: impl IntoReactive<SharedString> + 'static, controls: View) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(summary)
                .text_size(px(11.5))
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(controls),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::element::Environment;
    use nsh_core::platform::Os;
    use nsh_core::{
        ApproxTextEngine, Core, MountItem, NodeId, element::Root, geometry::Points, geometry::Size,
    };

    fn new_core() -> Core<ApproxTextEngine> {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core
    }

    fn node_for(items: &[MountItem], label: &str) -> NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text == label => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn ancestors(items: &[MountItem], child: NodeId) -> Vec<NodeId> {
        let mut out = vec![child];
        let mut cur = child;
        while let Some(parent) = items.iter().rev().find_map(|item| match item {
            MountItem::Insert {
                parent, child: c, ..
            } if *c == cur => Some(*parent),
            _ => None,
        }) {
            out.push(parent);
            cur = parent;
        }
        out
    }

    fn ancestor_sizes(
        core: &Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<Size<Points>> {
        let node = node_for(items, label);
        ancestors(items, node)
            .into_iter()
            .filter_map(|id| core.measure(id).map(|m| m.frame.size))
            .collect()
    }

    #[component]
    fn CopySurface() -> impl IntoElement {
        let copy = CopyAction::new();
        view()
            .flex_col()
            .child(copy.button("Copy path".into(), || Some("/var/lib/zaook/files".into())))
            .child(copy.feedback())
    }

    #[test]
    fn copy_waits_for_the_platform_and_allows_a_retry_after_refusal() {
        use nsh_core::{Command, PayloadValue, ROOT_ID};

        let mut core = new_core();
        core.set_environment(Environment {
            os: Os::Web,
            clipboard_write_result: true,
            window: Size::new(Points(1280.0), Points(800.0)),
            ..Default::default()
        });
        core.mount_root(&Root::new::<CopySurface>(|| ()));
        let items = core.commit().unwrap().items;
        let copy = items
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props.accessibility.label.as_deref() == Some("Copy path") =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("copy control");

        let has_feedback = |items: &[MountItem], key: &str| {
            items.iter().any(|item| {
                matches!(item,
                    MountItem::Text { text, .. } if text.text.ends_with(key)
                )
            })
        };
        for (written, feedback) in [(false, "chrome5_copy_failed"), (true, "chrome5_copied")] {
            core.component_event(copy, EventKind::Press, &EventPayload::None);
            let writing = core.commit().unwrap().items;
            assert!(writing.iter().any(|item| matches!(item,
                MountItem::Command { command: Command::SetClipboard(text), .. }
                    if text == "/var/lib/zaook/files"
            )));
            assert!(has_feedback(&writing, "chrome5_copying"));
            assert!(writing.iter().any(|item| matches!(item,
                MountItem::ViewProps { id, props } if *id == copy && props.accessibility.state.disabled
            )));
            core.component_event(copy, EventKind::Press, &EventPayload::None);
            assert!(
                !core
                    .commit()
                    .is_some_and(|batch| batch.items.iter().any(|item| matches!(
                        item,
                        MountItem::Command {
                            command: Command::SetClipboard(_),
                            ..
                        }
                    )))
            );

            assert!(core.component_event(
                ROOT_ID,
                EventKind::ClipboardWrite,
                &EventPayload::Map(vec![("written", PayloadValue::Bool(written))]),
            ));
            core.run_component_tasks();
            let result = core.commit().unwrap().items;
            assert!(has_feedback(&result, feedback));
        }
    }

    #[component]
    fn PageSurface() -> impl IntoElement {
        page_shell(page_body(
            view()
                .w_full()
                .flex_col()
                .gap(px(PAGE_GAP))
                .child(page_header(
                    SharedString::from("PAGE TITLE"),
                    SharedString::from("PAGE SUB"),
                    action_group().child(text("ACT")),
                )),
        ))
    }

    #[test]
    fn page_body_is_full_width_without_max_w() {
        let mut core = new_core();
        core.mount_root(&Root::new::<PageSurface>(|| ()));
        let items = core.commit().unwrap().items;
        let sizes = ancestor_sizes(&core, &items, "PAGE TITLE");
        assert!(sizes.iter().any(|s| s.width.0 == 1280.0 - PAGE_PAD_X * 2.0));
        node_for(&items, "PAGE SUB");
        node_for(&items, "ACT");
    }

    #[component]
    fn HeadingSurface() -> impl IntoElement {
        with_page_heading("PAGE TITLE".into(), "PAGE SUB".into(), || {
            page_shell(view().w_full().child(text("BODY")))
        })
    }

    #[test]
    fn page_shell_renders_current_page_heading_from_context() {
        let mut core = new_core();
        core.mount_root(&Root::new::<HeadingSurface>(|| ()));
        let items = core.commit().unwrap().items;
        node_for(&items, "PAGE TITLE");
        node_for(&items, "PAGE SUB");
        node_for(&items, "BODY");
    }

    #[component]
    fn SplitSurface() -> impl IntoElement {
        view().w_full().h_full().flex_col().child(split_layout(
            SIDE_NAV_W,
            view().child(side_nav_item("NAV ITEM", || true, || {})),
            split_content(view().child(text("MAIN BODY"))),
        ))
    }

    #[test]
    fn split_layout_gives_content_the_remaining_width() {
        let mut core = new_core();
        core.mount_root(&Root::new::<SplitSurface>(|| ()));
        let items = core.commit().unwrap().items;
        let sizes = ancestor_sizes(&core, &items, "MAIN BODY");
        assert!(
            sizes
                .iter()
                .any(|s| s.width.0 == 1280.0 - SIDE_NAV_W - PAGE_PAD_X * 2.0)
        );
        node_for(&items, "NAV ITEM");
    }

    fn has_role(items: &[MountItem], id: NodeId, role: AccessibilityRole) -> bool {
        items.iter().rev().any(|item| match item {
            MountItem::ViewProps { id: node, props } => {
                *node == id && props.accessibility.role == role
            }
            _ => false,
        })
    }

    fn tab_node_for(items: &[MountItem], label: &str) -> NodeId {
        let text = node_for(items, label);
        ancestors(items, text)
            .into_iter()
            .find(|id| has_role(items, *id, AccessibilityRole::Tab))
            .unwrap_or_else(|| panic!("missing tab for: {label}"))
    }

    fn tab_selected(items: &[MountItem], id: NodeId) -> bool {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps { id: node, props } if *node == id => {
                    Some(props.accessibility.state.selected)
                }
                _ => None,
            })
            .unwrap_or(false)
    }

    fn tab_controls(items: &[MountItem], id: NodeId) -> Vec<NodeId> {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewProps { id: node, props } if *node == id => {
                    Some(props.accessibility.controls.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[component]
    fn ModuleTabsSurface() -> impl IntoElement {
        let selected = signal(0_usize);
        let panel = element_ref();
        view()
            .flex_col()
            .child(module_tabs(
                "Module views",
                panel,
                vec![
                    ModuleTab::new(0_usize, "Overview"),
                    ModuleTab::new(1_usize, "Containers")
                        .badge(move || 2_usize)
                        .badge_tone(Tone::Warning),
                ],
                move || Some(selected.get()),
                move |next| selected.set(next),
            ))
            .child(
                view()
                    .role(AccessibilityRole::TabPanel)
                    .element_ref(&panel)
                    .child(text("PANEL BODY")),
            )
    }

    #[test]
    fn module_tabs_marks_selected_tab_and_binds_the_tab_panel() {
        let mut core = new_core();
        core.mount_root(&Root::new::<ModuleTabsSurface>(|| ()));
        let items = core.commit().unwrap().items;

        assert!(items.iter().any(|item| matches!(
            item,
            MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::Tablist
                    && props.accessibility.orientation == Some(Axis::Horizontal)
                    && props.accessibility.label.as_deref() == Some("Module views")
        )));

        let panel = {
            let text = node_for(&items, "PANEL BODY");
            ancestors(&items, text)
                .into_iter()
                .find(|id| has_role(&items, *id, AccessibilityRole::TabPanel))
                .expect("tab panel")
        };
        let overview = tab_node_for(&items, "Overview");
        let containers = tab_node_for(&items, "Containers");
        assert!(tab_selected(&items, overview));
        assert!(!tab_selected(&items, containers));
        assert_eq!(tab_controls(&items, overview), vec![panel]);
        assert_eq!(tab_controls(&items, containers), vec![panel]);
        node_for(&items, "2");
    }

    #[test]
    fn module_tabs_press_moves_selection_to_the_pressed_tab() {
        let mut core = new_core();
        core.mount_root(&Root::new::<ModuleTabsSurface>(|| ()));
        let mut items = core.commit().unwrap().items;
        let overview = tab_node_for(&items, "Overview");
        let containers = tab_node_for(&items, "Containers");

        core.component_event(containers, EventKind::Press, &EventPayload::None);
        items.extend(core.commit().map(|batch| batch.items).unwrap_or_default());
        assert!(!tab_selected(&items, overview));
        assert!(tab_selected(&items, containers));
    }

    #[component]
    fn TableSurface() -> impl IntoElement {
        page_shell(page_body(
            view()
                .w_full()
                .flex_col()
                .gap(px(PAGE_GAP))
                .child(
                    table_panel().child(table_head().child(th("COL"))).child(
                        table_row()
                            .child(view().flex_1().min_w(px(0.0)).child(td("ROW CELL")))
                            .child(view().flex_1().min_w(px(0.0)).child(td_mono("LOG CELL"))),
                    ),
                )
                .child(empty_state(
                    SharedString::from("EMPTY TITLE"),
                    Some("EMPTY DESC".into()),
                    None,
                ))
                .child(loading_state("LOADING LABEL")),
        ))
    }

    #[test]
    fn table_rows_keep_the_standard_height_and_full_width() {
        let mut core = new_core();
        core.mount_root(&Root::new::<TableSurface>(|| ()));
        let items = core.commit().unwrap().items;
        let full = 1280.0 - PAGE_PAD_X * 2.0;
        let sizes = ancestor_sizes(&core, &items, "ROW CELL");
        assert!(
            sizes
                .iter()
                .any(|s| s.width.0 == full && s.height.0 >= TABLE_ROW_H)
        );
        assert!(
            ancestor_sizes(&core, &items, "LOG CELL")
                .iter()
                .any(|s| s.width.0 == full && s.height.0 >= TABLE_ROW_H)
        );
        let head = ancestor_sizes(&core, &items, "COL");
        assert!(head.iter().any(|s| s.height.0 >= TABLE_HEAD_H));
        node_for(&items, "EMPTY TITLE");
        node_for(&items, "EMPTY DESC");
        node_for(&items, "LOADING LABEL");
    }
}
