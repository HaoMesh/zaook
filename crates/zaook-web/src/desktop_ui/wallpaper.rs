//! 桌面壁纸：6 套适配浅/深主题的纯矢量渐变与柔光预设。
use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::{prelude::*, t};

use super::Desktop;
#[cfg(target_arch = "wasm32")]
use super::{WALLPAPER_KEY, try_save_flag};
use crate::{
    icons::{Icon, ui_icon},
    ui::{ModalFrame, Tone, button_primary_state, inline_alert, modal_frame, status_badge},
    ui_layout::{error_state, text_tooltip},
};

pub(crate) const COUNT: u8 = 6;

pub(crate) fn name(kind: u8) -> String {
    match kind % COUNT {
        0 => t!("desktop_ui.wallpaper_name_0"),
        1 => t!("desktop_ui.wallpaper_name_1"),
        2 => t!("desktop_ui.wallpaper_name_2"),
        3 => t!("desktop_ui.wallpaper_name_3"),
        4 => t!("desktop_ui.wallpaper_name_4"),
        _ => t!("desktop_ui.wallpaper_name_5"),
    }
}

#[derive(Clone, Copy)]
enum Token {
    Primary,
    Accent,
    Muted,
    Border,
    Destructive,
    Success,
    Warning,
    Info,
    Folder,
    Cyan,
    Violet,
    Amber,
    Emerald,
}

impl Token {
    fn resolve(self) -> AdaptiveColor {
        match self {
            Self::Primary => theme().primary,
            Self::Accent => theme().accent,
            Self::Muted => theme().muted,
            Self::Border => theme().border,
            Self::Destructive => theme().destructive,
            Self::Success => theme().color("success").unwrap_or(theme().primary),
            Self::Warning => theme().color("warning").unwrap_or(theme().primary),
            Self::Info => theme()
                .color("info")
                .or_else(|| theme().color("file-text"))
                .unwrap_or(theme().primary),
            Self::Folder => theme().color("folder").unwrap_or(theme().primary),
            Self::Cyan => theme().color("file-audio").unwrap_or(theme().primary),
            Self::Violet => theme().color("file-code").unwrap_or(theme().primary),
            Self::Amber => theme().color("file-archive").unwrap_or(theme().primary),
            Self::Emerald => theme().color("file-image").unwrap_or(theme().primary),
        }
    }

    fn alpha(self, opacity: f32) -> AdaptiveColor {
        self.resolve().opacity(opacity)
    }
}

// 缩略图只绘制主题色和细线，不在选择器内重复绘制全屏模糊层。
pub(crate) fn swatch(kind: u8) -> View {
    let preview = view()
        .w_full()
        .aspect_ratio(16.0 / 10.0)
        .flex_none()
        .rounded(px(8.0))
        .overflow_hidden()
        .pointer_events(PointerEvents::None);
    match kind % COUNT {
        0 => preview
            .bg_linear_to_br()
            .gradient_from(move || Token::Amber.alpha(0.90))
            .gradient_via(move || Token::Folder.alpha(0.42))
            .gradient_to(move || Token::Violet.alpha(0.82)),
        1 => preview
            .bg_linear_to_b()
            .gradient_from(move || Token::Cyan.alpha(0.74))
            .gradient_via(move || Token::Info.resolve())
            .gradient_to(move || Token::Info.alpha(0.28))
            .bg(move || theme().color("file").unwrap_or(theme().primary)),
        2 => preview
            .bg_linear_to_tr()
            .gradient_from(move || Token::Emerald.alpha(0.88))
            .gradient_via(move || Token::Cyan.alpha(0.54))
            .gradient_to(move || Token::Violet.alpha(0.96)),
        3 => preview
            .bg_linear_to_br()
            .gradient_from(move || Token::Folder.resolve())
            .gradient_via(move || Token::Amber.alpha(0.72))
            .gradient_to(move || Token::Destructive.alpha(0.92)),
        4 => preview
            .bg_linear_to_br()
            .gradient_from(move || theme().muted_foreground.opacity(0.50))
            .gradient_to(move || Token::Info.alpha(0.48))
            .children((1..8).map(|i| {
                view()
                    .absolute()
                    .left(relative(i as f32 / 8.0))
                    .w(px(1.0))
                    .h_full()
                    .bg(move || theme().card.opacity(0.60))
            }))
            .children((1..5).map(|i| {
                view()
                    .absolute()
                    .top(relative(i as f32 / 5.0))
                    .h(px(1.0))
                    .w_full()
                    .bg(move || theme().card.opacity(0.60))
            })),
        _ => preview
            .bg_linear_to_br()
            .gradient_from(move || theme().background)
            .gradient_to(move || theme().muted_foreground.opacity(0.36)),
    }
}

fn card(desk: Desktop, kind: u8, feedback: Signal<Option<Result<(), String>>>) -> impl IntoElement {
    let selected = move || desk.wallpaper.get() == kind;
    let label = SharedString::from(name(kind));
    button()
        .flex_col()
        .min_w(px(0.0))
        .gap(px(6.0))
        .p(px(8.0))
        .rounded(px(12.0))
        .border_2()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .accessibility_label(label.clone())
        .tooltip(text_tooltip(label.clone()))
        .selected(selected)
        .on_press(move || {
            desk.wallpaper.set(kind);
            #[cfg(target_arch = "wasm32")]
            if let Err(detail) = try_save_flag(WALLPAPER_KEY, &kind.to_string()) {
                feedback.set(Some(Err(t!(
                    "chrome5_wallpaper_save_failed",
                    detail = detail
                ))));
                return;
            }
            feedback.set(Some(Ok(())));
        })
        .child(swatch(kind))
        .child(
            view()
                .w_full()
                .h(px(20.0))
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(label)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(13.0))
                        .text_color(move || theme().foreground),
                )
                .child(when(selected, || {
                    ui_icon(Icon::Check, 16.0).text_color(move || theme().primary)
                })),
        )
}

fn picker_cols() -> u16 {
    if window().width.0 < 480.0 { 2 } else { 3 }
}

pub(crate) fn picker(desk: Desktop) -> impl IntoElement {
    let close = move || desk.wallpaper_open.set(false);
    let done = SharedString::from(t!("desktop_ui.wallpaper_done"));
    let feedback = signal(None);
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    status_badge(
                        move || {
                            t!(
                                "chrome3_desktop_wallpaper_current",
                                name = name(desk.wallpaper.get())
                            )
                        },
                        || Tone::Info,
                    )
                    .flex_none(),
                )
                .child(
                    text(t!("chrome3_desktop_wallpaper_hint"))
                        .max_w(px(420.0))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view()
                .w_full()
                .grid()
                .grid_cols(picker_cols())
                .gap(px(14.0))
                .children((0..COUNT).map(move |kind| card(desk, kind, feedback))),
        );
    let footer =
        view()
            .w_full()
            .flex_col()
            .gap(px(8.0))
            .child(when(
                move || feedback.with(|feedback| matches!(feedback, Some(Err(_)))),
                move || {
                    error_state(move || {
                        feedback.with(|feedback| {
                            feedback
                                .as_ref()
                                .and_then(|result| result.as_ref().err())
                                .cloned()
                                .unwrap_or_default()
                        })
                    })
                },
            ))
            .child(when(
                move || feedback.with(|feedback| matches!(feedback, Some(Ok(())))),
                || {
                    inline_alert(t!("chrome5_wallpaper_applied"), || Tone::Success)
                        .role(AccessibilityRole::Status)
                },
            ))
            .child(view().flex_row().justify_end().child(
                button_primary_state(done.clone(), || false, close).accessibility_label(done),
            ));
    modal_frame(
        ModalFrame::new(
            t!("desktop_ui.wallpaper_picker"),
            720.0,
            Rc::new(close),
            body,
        )
        .subtitle(t!("chrome3_desktop_wallpaper_subtitle"))
        .footer(footer),
    )
}

#[derive(Clone, Copy)]
enum EdgeX {
    Left(f32),
    Right(f32),
}

#[derive(Clone, Copy)]
enum EdgeY {
    Top(f32),
    Bottom(f32),
}

#[derive(Clone, Copy)]
struct Orb {
    x: EdgeX,
    y: EdgeY,
    w: f32,
    h: f32,
    from: (Token, f32),
    via: (Token, f32),
    blur: f32,
}

#[derive(Clone, Copy)]
struct Band {
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    radius: Option<f32>,
    angle: f32,
    from: (Token, f32),
    via: (Token, f32),
    to: (Token, f32),
    blur: f32,
}

pub(crate) fn wallpaper(kind: Signal<u8>) -> impl IntoElement {
    view()
        .w_full()
        .h_full()
        .relative()
        .overflow_hidden()
        .pointer_events(PointerEvents::None)
        .bg(move || theme().background)
        .child(dynamic(move || match kind.get() % COUNT {
            0 => dawn_wallpaper(),
            1 => deep_sea_wallpaper(),
            2 => aurora_wallpaper(),
            3 => warm_sun_wallpaper(),
            4 => grid_wallpaper(),
            _ => minimal_wallpaper(),
        }))
}

fn layer_base() -> View {
    view().w_full().h_full().relative().overflow_hidden()
}

fn place_x(view: View, x: EdgeX) -> View {
    match x {
        EdgeX::Left(v) => view.left(relative(v)),
        EdgeX::Right(v) => view.right(relative(v)),
    }
}

fn place_y(view: View, y: EdgeY) -> View {
    match y {
        EdgeY::Top(v) => view.top(relative(v)),
        EdgeY::Bottom(v) => view.bottom(relative(v)),
    }
}

fn glow_orb(orb: Orb) -> View {
    let base = view()
        .absolute()
        .w(relative(orb.w))
        .h(relative(orb.h))
        .rounded_full()
        .bg_radial()
        .gradient_from(move || orb.from.0.alpha(orb.from.1))
        .gradient_via(move || orb.via.0.alpha(orb.via.1))
        .gradient_to(move || orb.via.0.alpha(0.0))
        .blur(px(orb.blur));
    place_y(place_x(base, orb.x), orb.y)
}

fn band_layer(band: Band) -> View {
    let base = view()
        .absolute()
        .left(relative(band.left))
        .top(relative(band.top))
        .w(relative(band.w))
        .h(relative(band.h))
        .rotate(deg(band.angle))
        .bg_linear_to_r()
        .gradient_from(move || band.from.0.alpha(band.from.1))
        .gradient_via(move || band.via.0.alpha(band.via.1))
        .gradient_to(move || band.to.0.alpha(band.to.1))
        .blur(px(band.blur));
    match band.radius {
        Some(r) => base.rounded(px(r)),
        None => base.rounded_full(),
    }
}

/// 0「晨曦」：暖色柔光球 + 斜向宽色带
fn dawn_wallpaper() -> View {
    layer_base()
        .bg_linear_to_br()
        .gradient_from(move || Token::Warning.alpha(0.14))
        .gradient_via(move || Token::Folder.alpha(0.08))
        .gradient_to(move || Token::Primary.alpha(0.06))
        .child(glow_orb(Orb {
            x: EdgeX::Right(-0.10),
            y: EdgeY::Top(-0.18),
            w: 0.62,
            h: 0.72,
            from: (Token::Warning, 0.28),
            via: (Token::Amber, 0.12),
            blur: 36.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Left(-0.12),
            y: EdgeY::Bottom(-0.22),
            w: 0.58,
            h: 0.68,
            from: (Token::Primary, 0.15),
            via: (Token::Folder, 0.09),
            blur: 40.0,
        }))
        .child(band_layer(Band {
            left: -0.18,
            top: 0.24,
            w: 1.36,
            h: 0.26,
            radius: Some(96.0),
            angle: -18.0,
            from: (Token::Warning, 0.09),
            via: (Token::Folder, 0.20),
            to: (Token::Warning, 0.06),
            blur: 14.0,
        }))
        .child(band_layer(Band {
            left: -0.12,
            top: 0.52,
            w: 1.28,
            h: 0.20,
            radius: Some(80.0),
            angle: -18.0,
            from: (Token::Primary, 0.06),
            via: (Token::Amber, 0.16),
            to: (Token::Primary, 0.09),
            blur: 18.0,
        }))
        .child(
            view()
                .absolute()
                .right(relative(0.08))
                .bottom(relative(0.14))
                .w(relative(0.42))
                .h(relative(0.16))
                .rounded_full()
                .bg_linear_to_r()
                .gradient_from(move || Token::Warning.alpha(0.12))
                .gradient_to(move || Token::Primary.alpha(0.0))
                .blur(px(20.0)),
        )
}

/// 1「深海」：纵向渐层感色块叠层 + 大圆弧
fn deep_sea_wallpaper() -> View {
    layer_base()
        .bg_linear_to_b()
        .gradient_from(move || Token::Primary.alpha(0.08))
        .gradient_via(move || Token::Info.alpha(0.15))
        .gradient_to(move || Token::Primary.alpha(0.18))
        .child(
            view()
                .absolute()
                .left(relative(-0.10))
                .bottom(relative(0.22))
                .w(relative(1.20))
                .h(relative(0.32))
                .rounded(px(120.0))
                .bg_linear_to_r()
                .gradient_from(move || Token::Info.alpha(0.08))
                .gradient_via(move || Token::Cyan.alpha(0.18))
                .gradient_to(move || Token::Info.alpha(0.10))
                .blur(px(18.0)),
        )
        .child(
            view()
                .absolute()
                .left(relative(-0.14))
                .bottom(relative(-0.12))
                .w(relative(1.28))
                .h(relative(0.38))
                .rounded(px(160.0))
                .bg_linear_to_r()
                .gradient_from(move || Token::Primary.alpha(0.20))
                .gradient_via(move || Token::Info.alpha(0.16))
                .gradient_to(move || Token::Primary.alpha(0.12))
                .blur(px(22.0)),
        )
        .child(
            view()
                .absolute()
                .right(relative(-0.18))
                .bottom(relative(-0.34))
                .w(relative(0.76))
                .h(relative(0.92))
                .rounded_full()
                .border_2()
                .border_color(move || Token::Info.alpha(0.16))
                .bg_radial()
                .gradient_from(move || Token::Info.alpha(0.24))
                .gradient_via(move || Token::Cyan.alpha(0.10))
                .gradient_to(move || Token::Cyan.alpha(0.0))
                .blur(px(8.0)),
        )
        .child(glow_orb(Orb {
            x: EdgeX::Left(-0.16),
            y: EdgeY::Top(-0.24),
            w: 0.64,
            h: 0.74,
            from: (Token::Cyan, 0.16),
            via: (Token::Info, 0.08),
            blur: 32.0,
        }))
        .child(
            view()
                .absolute()
                .right(relative(-0.08))
                .top(relative(-0.16))
                .w(relative(0.40))
                .h(relative(0.52))
                .rounded_full()
                .border_1()
                .border_color(move || Token::Info.alpha(0.18))
                .bg(move || Token::Cyan.alpha(0.08)),
        )
}

/// 2「极光」：多条斜向半透明飘带
fn aurora_wallpaper() -> View {
    layer_base()
        .bg_linear_to_br()
        .gradient_from(move || Token::Success.alpha(0.09))
        .gradient_via(move || Token::Primary.alpha(0.06))
        .gradient_to(move || Token::Violet.alpha(0.11))
        .child(band_layer(Band {
            left: -0.20,
            top: 0.10,
            w: 1.40,
            h: 0.24,
            radius: None,
            angle: -14.0,
            from: (Token::Success, 0.06),
            via: (Token::Success, 0.26),
            to: (Token::Cyan, 0.08),
            blur: 24.0,
        }))
        .child(band_layer(Band {
            left: -0.18,
            top: 0.34,
            w: 1.38,
            h: 0.28,
            radius: None,
            angle: -10.0,
            from: (Token::Primary, 0.08),
            via: (Token::Violet, 0.22),
            to: (Token::Success, 0.08),
            blur: 28.0,
        }))
        .child(band_layer(Band {
            left: -0.14,
            top: 0.58,
            w: 1.32,
            h: 0.22,
            radius: None,
            angle: -16.0,
            from: (Token::Folder, 0.05),
            via: (Token::Folder, 0.20),
            to: (Token::Emerald, 0.06),
            blur: 26.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Left(0.18),
            y: EdgeY::Top(-0.20),
            w: 0.50,
            h: 0.58,
            from: (Token::Emerald, 0.20),
            via: (Token::Success, 0.08),
            blur: 36.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Right(-0.12),
            y: EdgeY::Bottom(-0.18),
            w: 0.54,
            h: 0.62,
            from: (Token::Violet, 0.18),
            via: (Token::Primary, 0.08),
            blur: 38.0,
        }))
}

/// 3「暖阳」：顶部大光晕 + 底部波浪形块
fn warm_sun_wallpaper() -> View {
    layer_base()
        .bg_linear_to_b()
        .gradient_from(move || Token::Warning.alpha(0.12))
        .gradient_via(move || Token::Amber.alpha(0.06))
        .gradient_to(move || Token::Destructive.alpha(0.08))
        .child(glow_orb(Orb {
            x: EdgeX::Left(0.16),
            y: EdgeY::Top(-0.32),
            w: 0.68,
            h: 0.78,
            from: (Token::Warning, 0.28),
            via: (Token::Amber, 0.14),
            blur: 34.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Left(0.32),
            y: EdgeY::Top(-0.16),
            w: 0.36,
            h: 0.44,
            from: (Token::Warning, 0.30),
            via: (Token::Destructive, 0.10),
            blur: 20.0,
        }))
        .child(
            view()
                .absolute()
                .left(relative(-0.18))
                .bottom(relative(-0.28))
                .w(relative(0.86))
                .h(relative(0.54))
                .rounded_full()
                .rotate(deg(5.0))
                .bg_linear_to_tr()
                .gradient_from(move || Token::Destructive.alpha(0.18))
                .gradient_via(move || Token::Warning.alpha(0.14))
                .gradient_to(move || Token::Amber.alpha(0.08))
                .blur(px(14.0)),
        )
        .child(
            view()
                .absolute()
                .right(relative(-0.16))
                .bottom(relative(-0.30))
                .w(relative(0.84))
                .h(relative(0.50))
                .rounded_full()
                .rotate(deg(-6.0))
                .bg_linear_to_tl()
                .gradient_from(move || Token::Warning.alpha(0.20))
                .gradient_via(move || Token::Destructive.alpha(0.12))
                .gradient_to(move || Token::Amber.alpha(0.08))
                .blur(px(16.0)),
        )
        .child(
            view()
                .absolute()
                .left(relative(0.18))
                .bottom(relative(-0.36))
                .w(relative(0.68))
                .h(relative(0.46))
                .rounded_full()
                .bg_linear_to_t()
                .gradient_from(move || Token::Amber.alpha(0.18))
                .gradient_to(move || Token::Destructive.alpha(0.08))
                .blur(px(12.0)),
        )
}

/// 4「格子」：等距半透明方格阵列 + 角落柔光
fn grid_wallpaper() -> View {
    let mut root = layer_base()
        .bg_linear_to_br()
        .gradient_from(move || Token::Muted.alpha(0.22))
        .gradient_via(move || Token::Accent.alpha(0.10))
        .gradient_to(move || Token::Primary.alpha(0.06))
        .child(glow_orb(Orb {
            x: EdgeX::Right(-0.14),
            y: EdgeY::Top(-0.20),
            w: 0.56,
            h: 0.66,
            from: (Token::Primary, 0.14),
            via: (Token::Accent, 0.08),
            blur: 34.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Left(-0.12),
            y: EdgeY::Bottom(-0.22),
            w: 0.54,
            h: 0.64,
            from: (Token::Accent, 0.24),
            via: (Token::Muted, 0.10),
            blur: 36.0,
        }));

    for row in 0..4usize {
        for col in 0..6usize {
            let (token, opacity) = match (row + col) % 3 {
                0 => (Token::Muted, 0.22),
                1 => (Token::Primary, 0.08),
                _ => (Token::Muted, 0.12),
            };
            root = root.child(
                view()
                    .absolute()
                    .left(relative(0.04 + col as f32 * 0.155))
                    .top(relative(0.06 + row as f32 * 0.225))
                    .w(relative(0.13))
                    .h(relative(0.185))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(move || Token::Border.alpha(0.28))
                    .bg(move || token.alpha(opacity)),
            );
        }
    }

    root
}

/// 5「极简」：大面积单色底 + 柔和大圆形光斑
fn minimal_wallpaper() -> View {
    layer_base()
        .bg_linear_to_br()
        .gradient_from(move || Token::Accent.alpha(0.18))
        .gradient_via(move || Token::Accent.alpha(0.0))
        .gradient_to(move || Token::Primary.alpha(0.06))
        .child(glow_orb(Orb {
            x: EdgeX::Right(-0.14),
            y: EdgeY::Top(-0.22),
            w: 0.66,
            h: 0.78,
            from: (Token::Primary, 0.14),
            via: (Token::Accent, 0.12),
            blur: 42.0,
        }))
        .child(glow_orb(Orb {
            x: EdgeX::Left(-0.16),
            y: EdgeY::Bottom(-0.26),
            w: 0.60,
            h: 0.72,
            from: (Token::Accent, 0.26),
            via: (Token::Primary, 0.08),
            blur: 38.0,
        }))
        .child(
            view()
                .absolute()
                .left(relative(0.24))
                .top(relative(0.14))
                .w(relative(0.52))
                .h(relative(0.72))
                .rounded_full()
                .border_1()
                .border_color(move || Token::Border.alpha(0.26))
                .bg(move || Token::Accent.alpha(0.08)),
        )
}
