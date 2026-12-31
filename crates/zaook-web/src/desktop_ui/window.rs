use nsh_base::{button, theme};
use nsh_core::{TouchEvent, TouchPhase, prelude::*};

use super::{
    Desktop, MAX_WINDOWS, RenderPage,
    state::{
        AppId, DOCK_RESERVE, Rect, SnapPreview, SnapZone, TOPBAR_HEIGHT, WindowId, WindowMode,
    },
};
use crate::icons::ui_icon;
use crate::ui_layout::text_tooltip;

#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Start,
    End,
    Fixed,
}

impl Edge {
    // 固定对边；拖过最小尺寸或工作区边缘时不让整扇窗口跟着滑动。
    fn resize(
        self,
        origin: f32,
        size: f32,
        delta: f32,
        min: f32,
        low: f32,
        high: f32,
    ) -> (f32, f32) {
        match self {
            Self::Start => {
                let end = origin + size;
                let start = (origin + delta).max(low).min(end - min);
                (start, end - start)
            }
            Self::End => (origin, (size + delta).min(high - origin).max(min)),
            Self::Fixed => (origin, size),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DragKind {
    Move,
    Resize(Edge, Edge),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct DragSession {
    id: WindowId,
    kind: DragKind,
    start: Point<Points>,
    rect: Rect,
}

type Drag = Signal<Option<DragSession>>;

fn snap_zone_at(at: Point<Points>, viewport: (f32, f32)) -> Option<SnapZone> {
    if at.x.0 <= 16.0 {
        Some(SnapZone::Left)
    } else if at.x.0 >= viewport.0 - 16.0 {
        Some(SnapZone::Right)
    } else if at.y.0 <= TOPBAR_HEIGHT + 8.0 {
        Some(SnapZone::Maximize)
    } else {
        None
    }
}

impl DragSession {
    fn begin(desk: Desktop, drag: Drag, id: WindowId, kind: DragKind, start: Point<Points>) {
        desk.focus(id);
        drag.set(desk.state.with_untracked(|st| {
            let w = st.get(id).filter(|w| w.mode == WindowMode::Normal)?;
            Some(Self {
                id,
                kind,
                start,
                rect: w.rect,
            })
        }));
    }

    pub(super) fn apply(self, desk: Desktop, at: Point<Points>) {
        let viewport = desk.viewport.get_untracked();
        let dx = at.x.0 - self.start.x.0;
        let dy = at.y.0 - self.start.y.0;
        let Rect { x, y, w, h } = self.rect;
        let mut preview = None;
        desk.state.update(|st| match self.kind {
            DragKind::Move => {
                st.move_to(self.id, x + dx, y + dy, viewport);
                preview = snap_zone_at(at, viewport).and_then(|zone| {
                    st.snap_rect(self.id, zone, viewport)
                        .map(|rect| SnapPreview { id: self.id, rect })
                });
            }
            DragKind::Resize(horizontal, vertical) => {
                let Some(window) = st.get(self.id) else {
                    return;
                };
                let (min_w, min_h) = window.app.min_size();
                let (x, w) = horizontal.resize(x, w, dx, min_w, 0.0, viewport.0);
                let (y, h) =
                    vertical.resize(y, h, dy, min_h, TOPBAR_HEIGHT, viewport.1 - DOCK_RESERVE);
                st.resize_to(self.id, Rect { x, y, w, h }, viewport);
            }
        });
        desk.snap.set(preview);
    }

    pub(super) fn finish(self, desk: Desktop, drag: Drag, at: Point<Points>) {
        if matches!(self.kind, DragKind::Move)
            && desk
                .snap
                .with_untracked(|s| s.is_some_and(|p| p.id == self.id))
        {
            let viewport = desk.viewport.get_untracked();
            if let Some(zone) = snap_zone_at(at, viewport) {
                desk.state.update(|st| {
                    st.snap_to(self.id, zone, viewport);
                });
            }
        }
        drag.set(None);
        desk.snap.set(None);
        desk.persist_layout();
    }
}

fn handles(desk: Desktop, drag: Drag, id: WindowId) -> impl Iterator<Item = View> {
    use Edge::*;
    [
        (Start, Fixed, Cursor::EwResize),
        (End, Fixed, Cursor::EwResize),
        (Fixed, Start, Cursor::NsResize),
        (Fixed, End, Cursor::NsResize),
        (Start, Start, Cursor::NwseResize),
        (Start, End, Cursor::NeswResize),
        (End, Start, Cursor::NeswResize),
        (End, End, Cursor::NwseResize),
    ]
    .into_iter()
    .map(move |(x, y, cursor)| {
        let corner = x != Fixed && y != Fixed;
        let size = px(if corner { 12.0 } else { 8.0 });
        let handle = view()
            .absolute()
            .cursor(cursor)
            .on_press_down(move |e: &PressEvent| {
                DragSession::begin(desk, drag, id, DragKind::Resize(x, y), e.page_position);
            });
        let handle = match x {
            Start => handle.left(px(0.0)).w(size),
            End => handle.right(px(0.0)).w(size),
            Fixed => handle.left(px(12.0)).right(px(12.0)),
        };
        let handle = match y {
            Start => handle.top(px(0.0)).h(size),
            End => handle.bottom(px(0.0)).h(size),
            Fixed => handle.top(px(12.0)).bottom(px(12.0)),
        };
        if (x, y) == (End, End) {
            handle.child(
                text("◢")
                    .text_size(px(10.0))
                    .text_color(move || theme().muted_foreground),
            )
        } else {
            handle
        }
    })
}

fn control() -> nsh_base::ButtonElement {
    button()
        .w(px(30.0))
        .h(px(24.0))
        .flex_none()
        .rounded(px(6.0))
        .items_center()
        .justify_center()
        .hover(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.bg(move || theme().accent))
}

pub(super) fn close_button(close: impl Fn() + 'static) -> nsh_base::ButtonElement {
    control()
        .accessibility_label(nsh_core::t!("desktop_ui.window_close"))
        .tooltip(text_tooltip(nsh_core::t!("desktop_ui.window_close")))
        .hover(|s| s.bg(move || theme().destructive.opacity(0.15)))
        .on_press(close)
        .child(
            text("×")
                .text_size(px(17.0))
                .text_color(move || theme().destructive),
        )
}

fn floating_window(desk: Desktop, drag: Drag, id: WindowId, app: AppId, body: AnyElement) -> View {
    let page = app.to_page();
    let frame = computed(move || desk.state.with(|st| st.get(id).cloned()));
    let maximized = computed(move || {
        frame.with(|w| w.as_ref().is_some_and(|w| w.mode == WindowMode::Maximized))
    });
    let focused = move || desk.active.get() == Some(app);
    let maximize = move || {
        let viewport = desk.viewport.get_untracked();
        desk.state.update(|st| {
            st.toggle_maximize(id, viewport);
        });
        desk.persist_layout();
    };
    let title = view()
        .h(px(36.0))
        .flex_none()
        .flex_row()
        .items_center()
        .pr(px(8.0))
        .gap(px(2.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || {
            if focused() {
                theme().primary.opacity(0.09)
            } else {
                theme().card
            }
        })
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex_row()
                .items_center()
                .pl(px(14.0))
                .gap(px(8.0))
                .cursor(move || {
                    if maximized.get() {
                        Cursor::Default
                    } else {
                        Cursor::Move
                    }
                })
                .on_press_down(move |e: &PressEvent| {
                    DragSession::begin(desk, drag, id, DragKind::Move, e.page_position);
                })
                .on_press(move |e: &PressEvent| {
                    if e.clicks == 2 {
                        maximize();
                    }
                })
                .tooltip(text_tooltip(page.title()))
                .child(ui_icon(page.icon(), 16.0).text_color(move || theme().primary))
                .child(
                    text(page.title())
                        .min_w(px(0.0))
                        .max_w_full()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            control()
                .accessibility_label(nsh_core::t!("desktop_ui.window_minimize"))
                .tooltip(text_tooltip(nsh_core::t!("desktop_ui.window_minimize")))
                .on_press(move || {
                    desk.state.update(|st| {
                        st.minimize(id);
                    });
                    desk.persist_layout();
                })
                .child(
                    text("−")
                        .text_size(px(16.0))
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            control()
                .accessibility_label(move || {
                    Some(SharedString::from(if maximized.get() {
                        nsh_core::t!("desktop_ui.window_restore")
                    } else {
                        nsh_core::t!("desktop_ui.window_maximize")
                    }))
                })
                .tooltip(text_tooltip(move || {
                    if maximized.get() {
                        nsh_core::t!("desktop_ui.window_restore")
                    } else {
                        nsh_core::t!("desktop_ui.window_maximize")
                    }
                }))
                .on_press(maximize)
                .child(
                    text(move || if maximized.get() { "❐" } else { "□" })
                        .text_size(px(14.0))
                        .text_color(move || theme().foreground),
                ),
        )
        .child(close_button(move || {
            desk.state.update(|st| {
                st.close(id);
            });
            desk.persist_layout();
            desk.notice.set(None);
        }));

    view()
        .absolute()
        .flex_col()
        .overflow_hidden()
        .border_1()
        .border_color(move || {
            if focused() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || theme().background)
        .shadow_lg()
        .style_when(move || !maximized.get(), |s| s.rounded(px(12.0)))
        .style_with(move |s| {
            frame.with(|window| {
                let Some(window) = window else {
                    return s.invisible();
                };
                let Rect { x, y, w, h } = window.rect;
                let s = s
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .z_index(window.z_index as i32);
                if window.mode == WindowMode::Minimized {
                    s.invisible()
                } else {
                    s
                }
            })
        })
        // Touch 沿命中路径冒泡（含鼠标），不抢占子控件的按下、输入、选区。
        .on_touch(move |event: &TouchEvent| match event.phase {
            TouchPhase::Start => desk.focus(id),
            TouchPhase::End => {
                if let Some(session) = drag.get_untracked() {
                    if let Some(pt) = event
                        .points
                        .iter()
                        .find(|p| p.changed)
                        .or_else(|| event.points.first())
                    {
                        session.finish(desk, drag, pt.page);
                    } else {
                        drag.set(None);
                        desk.snap.set(None);
                        desk.persist_layout();
                    }
                }
            }
            TouchPhase::Cancel => {
                drag.set(None);
                desk.snap.set(None);
            }
            TouchPhase::Move => {}
        })
        .child(title)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex_col()
                .overflow_hidden()
                .child(body),
        )
        .child(when(
            move || !maximized.get(),
            move || handles(desk, drag, id).collect::<Vec<_>>(),
        ))
}

pub(super) fn windows(desk: Desktop, drag: Drag, render: RenderPage) -> AnyElement {
    // 仅增删窗口时才为 each 分配列表。移动、缩放和切换层级只更新各自的外框。
    let keys = computed(move || {
        desk.state.with(|st| {
            std::array::from_fn::<_, MAX_WINDOWS, _>(|i| st.windows().get(i).map(|w| (w.id, w.app)))
        })
    });
    each(
        move || keys.with(|keys| keys.iter().flatten().copied().collect::<Vec<_>>()),
        |&(id, _)| id,
        move |item, _| {
            let (id, app) = item.get_untracked();
            floating_window(desk, drag, id, app, render(app.to_page()))
        },
    )
}
