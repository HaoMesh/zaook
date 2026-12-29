//! 首次启动引导与登录页面。

use nsh_base::theme;
use nsh_core::prelude::*;

use crate::ui::{
    Tone, button_primary_state, button_secondary_state, field_group, inline_alert, kv_row,
    password_field, status_badge, text_field, theme_option,
};
use crate::{HealthData, ThemeMode};

#[derive(Clone, Copy)]
pub struct LoginContext {
    pub username: Signal<String>,
    pub password: Signal<String>,
    pub totp_code: Signal<String>,
    pub totp_needed: Signal<bool>,
    pub error: Signal<SharedString>,
    pub busy: Signal<bool>,
}

#[derive(Clone, Copy)]
pub struct OnboardingContext {
    pub step: Signal<u8>,
    pub username: Signal<String>,
    pub password: Signal<String>,
    pub confirm: Signal<String>,
    pub theme: Signal<ThemeMode>,
    pub error: Signal<SharedString>,
    pub busy: Signal<bool>,
    pub health: Signal<Option<HealthData>>,
    pub health_error: Signal<Option<SharedString>>,
    pub checking: Signal<bool>,
}

fn auth_logo(size: f32) -> View {
    view()
        .w(px(size))
        .h(px(size))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(size * 0.28))
        .bg(move || theme().primary)
        .child(
            text("z")
                .text_size(px(size * 0.5))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().primary_foreground),
        )
}

/// Shown while `/api/v1/auth/status` is being checked on startup.
pub fn auth_loading_view() -> impl IntoElement {
    view()
        .flex_1()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .child(auth_logo(46.0))
        .child(
            text(nsh_core::t!("auth.checking"))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(nsh_core::t!("auth.checking_hint"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

static DEV_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Records whether the backend is a debug build (development environment).
pub fn set_dev_mode(enabled: bool) {
    DEV_MODE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_arch = "wasm32")]
fn is_local_hostname() -> bool {
    web_sys::window()
        .and_then(|w| w.location().hostname().ok())
        .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

#[cfg(not(target_arch = "wasm32"))]
fn is_local_hostname() -> bool {
    false
}

fn is_local_dev() -> bool {
    is_local_hostname() || DEV_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Centered login card.
pub fn login_page(ctx: LoginContext, on_submit: impl Fn() + Copy + 'static) -> impl IntoElement {
    let username = ctx.username;
    let password = ctx.password;
    let error = ctx.error;
    let busy = ctx.busy;
    let wall = signal(crate::desktop_ui::load_wallpaper());
    let dev = is_local_dev();

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .relative()
        .overflow_hidden()
        .child(
            view()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w_full()
                .h_full()
                .child(crate::desktop_ui::wallpaper::wallpaper(wall)),
        )
        .child(
            view()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w_full()
                .h_full()
                .pointer_events(PointerEvents::None)
                .bg(move || theme().background.opacity(0.30)),
        )
        .child(
            scroll()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w_full()
                .h_full()
                .child(
                    view()
                        .w_full()
                        .min_h(move || px(window().height.0))
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(14.0))
                        .px(px(20.0))
                        .py(px(32.0))
                        .child(
                            view()
                                .w_full()
                                .max_w(px(400.0))
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .flex_col()
                                .gap(px(18.0))
                                .px(move || px(if window().width.0 < 480.0 { 18.0 } else { 28.0 }))
                                .py(move || px(if window().width.0 < 480.0 { 18.0 } else { 28.0 }))
                                .rounded(px(18.0))
                                .bg(move || theme().card.opacity(0.82))
                                .border_1()
                                .border_color(move || theme().border.opacity(0.6))
                                .shadow_lg()
                                .child(
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(auth_logo(48.0))
                                        .child(
                                            text(nsh_core::t!("app.name"))
                                                .text_size(px(20.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            text(nsh_core::t!("auth.brand_subtitle"))
                                                .text_size(px(12.0))
                                                .text_color(move || theme().muted_foreground),
                                        )
                                        .child(
                                            text(nsh_core::t!("auth.login.title"))
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            text(nsh_core::t!("auth.login.subtitle"))
                                                .text_size(px(12.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(
                                    view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(12.0))
                                        .child(field_group(
                                            nsh_core::t!("auth.login.username"),
                                            text_field(
                                                nsh_core::t!("auth.login.username_placeholder"),
                                                username,
                                                move |value| {
                                                    if !error.get_untracked().is_empty() {
                                                        error.set(SharedString::from(""));
                                                    }
                                                    username.set(value);
                                                },
                                            )
                                            .on_submit(move |_: &str| on_submit()),
                                            None,
                                        ))
                                        .child(field_group(
                                            nsh_core::t!("auth.login.password"),
                                            password_field(
                                                nsh_core::t!("auth.login.password_placeholder"),
                                                password,
                                                move |value| {
                                                    if !error.get_untracked().is_empty() {
                                                        error.set(SharedString::from(""));
                                                    }
                                                    password.set(value);
                                                },
                                            )
                                            .on_submit(move |_: &str| on_submit()),
                                            None,
                                        ))
                                        .child(when(
                                            move || ctx.totp_needed.get(),
                                            move || {
                                                field_group(
                                                    nsh_core::t!("auth.login.totp"),
                                                    text_field(
                                                        nsh_core::t!("auth.login.totp_placeholder"),
                                                        ctx.totp_code,
                                                        move |value| {
                                                            if !ctx.error.get_untracked().is_empty()
                                                            {
                                                                ctx.error
                                                                    .set(SharedString::from(""));
                                                            }
                                                            ctx.totp_code.set(value);
                                                        },
                                                    )
                                                    .on_submit(move |_: &str| on_submit()),
                                                    Some(nsh_core::t!("auth.login.totp_hint")),
                                                )
                                            },
                                        ))
                                        .child(when(
                                            move || !error.get().is_empty(),
                                            move || {
                                                inline_alert(move || error.get(), || Tone::Danger)
                                            },
                                        ))
                                        .child(
                                            button_primary_state(
                                                move || {
                                                    if busy.get() {
                                                        nsh_core::t!("auth.login.submitting")
                                                    } else {
                                                        nsh_core::t!("auth.login.submit")
                                                    }
                                                },
                                                move || busy.get(),
                                                on_submit,
                                            )
                                            .w_full(),
                                        ),
                                )
                                .child(when(
                                    move || dev,
                                    move || {
                                        view()
                                        .w_full()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .p(px(12.0))
                                        .rounded(px(12.0))
                                        .bg(move || theme().muted.opacity(0.55))
                                        .border_1()
                                        .border_color(move || theme().border)
                                        .child(
                                            view()
                                                .flex_row()
                                                .w_full()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    view()
                                                        .flex_none()
                                                        .rounded(px(6.0))
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .bg(move || theme().primary.opacity(0.15))
                                                        .child(
                                                            text(nsh_core::t!(
                                                                "auth.login.dev_badge"
                                                            ))
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(move || theme().primary),
                                                        ),
                                                )
                                                .child(
                                                    text(nsh_core::t!(
                                                        "auth.login.dev_credentials"
                                                    ))
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().foreground),
                                                ),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    text(nsh_core::t!("auth.login.dev_note"))
                                                        .text_size(px(11.0))
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        }),
                                                )
                                                .child(
                                                    button_secondary_state(
                                                        nsh_core::t!("auth.login.dev_one_click"),
                                                        move || busy.get(),
                                                        move || {
                                                            username.set("admin".to_string());
                                                            password.set("passw0rd!".to_string());
                                                            error.set(SharedString::from(""));
                                                            on_submit();
                                                        },
                                                    )
                                                    .h(px(30.0))
                                                    .flex_none(),
                                                ),
                                        )
                                    },
                                )),
                        )
                        .child(
                            text(format!(
                                "{} · {}",
                                nsh_core::t!("app.name"),
                                nsh_core::t!("auth.brand_subtitle")
                            ))
                            .text_size(px(11.0))
                            .text_color(move || theme().foreground.opacity(0.7)),
                        ),
                ),
        )
}

/// First-run onboarding wizard card with its four-step progress bar.
pub fn onboarding_page(
    ctx: OnboardingContext,
    on_check_health: impl Fn() + Copy + 'static,
    on_pick_theme: impl Fn(ThemeMode) + Copy + 'static,
    on_submit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let step = ctx.step;
    let username = ctx.username;
    let password = ctx.password;
    let confirm = ctx.confirm;
    let selected_theme = ctx.theme;
    let error = ctx.error;
    let busy = ctx.busy;
    let health = ctx.health;
    let health_error = ctx.health_error;
    let checking = ctx.checking;

    scroll().flex_1().w_full().min_w(px(0.0)).child(
        view()
            .w_full()
            .flex_col()
            .items_center()
            .px(px(20.0))
            .py(px(28.0))
            .child(
                view()
                    .w_full()
                    .max_w(px(480.0))
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex_col()
                    .gap(px(18.0))
                    .px(move || px(if window().width.0 < 480.0 { 18.0 } else { 28.0 }))
                    .py(move || px(if window().width.0 < 480.0 { 18.0 } else { 26.0 }))
                    .rounded(move || theme().radius)
                    .bg(move || theme().card)
                    .border_1()
                    .border_color(move || theme().border)
                    .child(onboarding_brand())
                    .child(step_indicator(step))
                    .child(when(
                        move || step.get() == 1,
                        move || step_check(health, health_error, checking, on_check_health, step),
                    ))
                    .child(when(
                        move || step.get() == 2,
                        move || step_admin(username, password, confirm, error, step),
                    ))
                    .child(when(
                        move || step.get() == 3,
                        move || step_theme(selected_theme, error, step, on_pick_theme),
                    ))
                    .child(when(
                        move || step.get() == 4,
                        move || {
                            step_confirm(username, selected_theme, error, busy, step, on_submit)
                        },
                    )),
            ),
    )
}

fn onboarding_brand() -> View {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(auth_logo(42.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(2.0))
                .child(
                    text(nsh_core::t!("auth.onboarding.badge"))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().primary),
                )
                .child(
                    text(nsh_core::t!("auth.onboarding.title"))
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    text(nsh_core::t!("auth.onboarding.subtitle"))
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

fn step_indicator(step: Signal<u8>) -> View {
    let title = move || match step.get() {
        1 => nsh_core::t!("auth.onboarding.steps.check"),
        2 => nsh_core::t!("auth.onboarding.steps.admin"),
        3 => nsh_core::t!("auth.onboarding.steps.theme"),
        _ => nsh_core::t!("auth.onboarding.steps.done"),
    };
    let mut bars: Vec<View> = Vec::new();
    for n in 1..=4u8 {
        bars.push(view().flex_1().h(px(4.0)).rounded(px(999.0)).bg(move || {
            if step.get() >= n {
                theme().primary
            } else {
                theme().muted
            }
        }));
    }
    view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(
            text(move || {
                let current = step.get().clamp(1, 4);
                nsh_core::t!("auth.onboarding.step_of", step = current, title = title())
            })
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(bars),
        )
}

fn step_header(title: String, desc: String) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(3.0))
        .child(
            text(title)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(desc)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

// ---------------------------------------------------------------------------
// Step 1: environment self-check
// ---------------------------------------------------------------------------

fn step_check(
    health: Signal<Option<HealthData>>,
    health_error: Signal<Option<SharedString>>,
    checking: Signal<bool>,
    on_check_health: impl Fn() + Copy + 'static,
    step: Signal<u8>,
) -> View {
    let service_label = move || {
        if checking.get() {
            nsh_core::t!("auth.onboarding.check.checking")
        } else {
            match health.get() {
                Some(h) if h.status == "ok" => nsh_core::t!("auth.onboarding.check.healthy"),
                Some(_) => nsh_core::t!("auth.onboarding.check.degraded"),
                None => nsh_core::t!("auth.onboarding.check.offline"),
            }
        }
    };
    let service_tone = move || {
        if checking.get() {
            Tone::Muted
        } else {
            match health.get() {
                Some(h) if h.status == "ok" => Tone::Success,
                Some(_) => Tone::Warning,
                None => Tone::Danger,
            }
        }
    };
    let db_label = move || {
        if checking.get() {
            nsh_core::t!("auth.onboarding.check.db_checking")
        } else {
            match health.get() {
                Some(h) if h.database == "ok" => nsh_core::t!("auth.onboarding.check.db_ok"),
                Some(_) => nsh_core::t!("auth.onboarding.check.db_error"),
                None => nsh_core::t!("common.unknown"),
            }
        }
    };
    let db_tone = move || {
        if checking.get() {
            Tone::Muted
        } else {
            match health.get() {
                Some(h) if h.database == "ok" => Tone::Success,
                Some(_) => Tone::Danger,
                None => Tone::Muted,
            }
        }
    };
    let version = move || {
        health
            .get()
            .map(|h| h.version)
            .unwrap_or_else(|| nsh_core::t!("common.unknown"))
    };
    let ready = move || health.get().is_some();
    let degraded = move || {
        health
            .get()
            .map(|h| h.status != "ok" || h.database != "ok")
            .unwrap_or(false)
    };

    view()
        .w_full()
        .flex_col()
        .gap(px(14.0))
        .child(step_header(
            nsh_core::t!("auth.onboarding.check.title"),
            nsh_core::t!("auth.onboarding.check.desc"),
        ))
        .child(
            view()
                .w_full()
                .flex_col()
                .px(px(14.0))
                .py(px(4.0))
                .rounded(px(10.0))
                .bg(move || theme().muted)
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .py(px(9.0))
                        .child(
                            text(nsh_core::t!("auth.onboarding.check.service"))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(status_badge(service_label, service_tone)),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .py(px(9.0))
                        .child(
                            text(nsh_core::t!("auth.onboarding.check.database"))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(status_badge(db_label, db_tone)),
                )
                .child(kv_row(
                    nsh_core::t!("auth.onboarding.check.version"),
                    version,
                )),
        )
        .child(when(
            move || health_error.get().is_some(),
            move || {
                inline_alert(
                    move || {
                        nsh_core::t!(
                            "auth.onboarding.check.failed",
                            detail = health_error
                                .get()
                                .map(|s| s.to_string())
                                .unwrap_or_default()
                        )
                    },
                    || Tone::Danger,
                )
            },
        ))
        .child(when(
            move || !checking.get() && ready() && !degraded(),
            move || {
                inline_alert(nsh_core::t!("auth.onboarding.check.passed"), || {
                    Tone::Success
                })
            },
        ))
        .child(when(
            move || !checking.get() && ready() && degraded(),
            move || {
                inline_alert(nsh_core::t!("auth.onboarding.check.degraded_hint"), || {
                    Tone::Warning
                })
            },
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(button_secondary_state(
                    nsh_core::t!("auth.onboarding.check.retry"),
                    move || checking.get(),
                    on_check_health,
                ))
                .child(button_primary_state(
                    nsh_core::t!("common.next"),
                    move || checking.get() || !ready(),
                    move || {
                        if !checking.get_untracked() && health.get_untracked().is_some() {
                            step.set(2);
                        }
                    },
                )),
        )
}

// ---------------------------------------------------------------------------
// Step 2: create administrator
// ---------------------------------------------------------------------------

fn step_admin(
    username: Signal<String>,
    password: Signal<String>,
    confirm: Signal<String>,
    error: Signal<SharedString>,
    step: Signal<u8>,
) -> View {
    let clear_error = move || {
        if !error.get_untracked().is_empty() {
            error.set(SharedString::from(""));
        }
    };

    view()
        .w_full()
        .flex_col()
        .gap(px(14.0))
        .child(step_header(
            nsh_core::t!("auth.onboarding.admin.title"),
            nsh_core::t!("auth.onboarding.admin.desc"),
        ))
        .child(field_group(
            nsh_core::t!("auth.onboarding.admin.username"),
            text_field(
                nsh_core::t!("auth.onboarding.admin.username_placeholder"),
                username,
                move |value| {
                    clear_error();
                    username.set(value);
                },
            ),
            Some(nsh_core::t!("auth.onboarding.admin.username_hint")),
        ))
        .child(field_group(
            nsh_core::t!("auth.onboarding.admin.password"),
            password_field(
                nsh_core::t!("auth.onboarding.admin.password_placeholder"),
                password,
                move |value| {
                    clear_error();
                    password.set(value);
                },
            ),
            Some(nsh_core::t!("auth.onboarding.admin.password_hint")),
        ))
        .child(field_group(
            nsh_core::t!("auth.onboarding.admin.confirm"),
            password_field(
                nsh_core::t!("auth.onboarding.admin.confirm_placeholder"),
                confirm,
                move |value| {
                    clear_error();
                    confirm.set(value);
                },
            ),
            None,
        ))
        .child(when(
            move || !error.get().is_empty(),
            move || inline_alert(move || error.get(), || Tone::Danger),
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(button_secondary_state(
                    nsh_core::t!("common.previous"),
                    || false,
                    move || {
                        error.set(SharedString::from(""));
                        step.set(1);
                    },
                ))
                .child(button_primary_state(
                    nsh_core::t!("common.next"),
                    || false,
                    move || {
                        let name = username.get_untracked();
                        let name_len = name.trim().chars().count();
                        if !(3..=32).contains(&name_len) {
                            error.set(SharedString::from(nsh_core::t!(
                                "auth.onboarding.admin.error_username"
                            )));
                            return;
                        }
                        let pwd = password.get_untracked();
                        if pwd.chars().count() < 8 {
                            error.set(SharedString::from(nsh_core::t!(
                                "auth.onboarding.admin.error_password"
                            )));
                            return;
                        }
                        if pwd != confirm.get_untracked() {
                            error.set(SharedString::from(nsh_core::t!(
                                "auth.onboarding.admin.error_password_mismatch"
                            )));
                            return;
                        }
                        error.set(SharedString::from(""));
                        step.set(3);
                    },
                )),
        )
}

// ---------------------------------------------------------------------------
// Step 3: appearance preference with instant preview
// ---------------------------------------------------------------------------

fn pick_theme_tile(
    mode: ThemeMode,
    selected_theme: Signal<ThemeMode>,
    on_pick_theme: impl Fn(ThemeMode) + Copy + 'static,
) -> View {
    let (title, desc) = match mode {
        ThemeMode::System => (
            nsh_core::t!("settings.theme_system"),
            nsh_core::t!("settings.theme_system_desc"),
        ),
        ThemeMode::Light => (
            nsh_core::t!("settings.theme_light"),
            nsh_core::t!("settings.theme_light_desc"),
        ),
        ThemeMode::Dark => (
            nsh_core::t!("settings.theme_dark"),
            nsh_core::t!("settings.theme_dark_desc"),
        ),
    };
    view().w_full().child(theme_option(
        title,
        desc,
        move || selected_theme.get() == mode,
        move || on_pick_theme(mode),
    ))
}

fn step_theme(
    selected_theme: Signal<ThemeMode>,
    error: Signal<SharedString>,
    step: Signal<u8>,
    on_pick_theme: impl Fn(ThemeMode) + Copy + 'static,
) -> View {
    view()
        .w_full()
        .flex_col()
        .gap(px(12.0))
        .child(step_header(
            nsh_core::t!("auth.onboarding.theme.title"),
            nsh_core::t!("auth.onboarding.theme.desc"),
        ))
        .child(
            text(move || {
                nsh_core::t!(
                    "auth.onboarding.theme.current",
                    theme = selected_theme.get().label()
                )
            })
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().foreground),
        )
        .child(pick_theme_tile(
            ThemeMode::System,
            selected_theme,
            on_pick_theme,
        ))
        .child(pick_theme_tile(
            ThemeMode::Light,
            selected_theme,
            on_pick_theme,
        ))
        .child(pick_theme_tile(
            ThemeMode::Dark,
            selected_theme,
            on_pick_theme,
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(button_secondary_state(
                    nsh_core::t!("common.previous"),
                    || false,
                    move || {
                        error.set(SharedString::from(""));
                        step.set(2);
                    },
                ))
                .child(button_primary_state(
                    nsh_core::t!("common.next"),
                    || false,
                    move || {
                        error.set(SharedString::from(""));
                        step.set(4);
                    },
                )),
        )
}

// ---------------------------------------------------------------------------
// Step 4: confirm and submit
// ---------------------------------------------------------------------------

fn step_confirm(
    username: Signal<String>,
    selected_theme: Signal<ThemeMode>,
    error: Signal<SharedString>,
    busy: Signal<bool>,
    step: Signal<u8>,
    on_submit: impl Fn() + Copy + 'static,
) -> View {
    let display_name = move || {
        let name = username.get();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            nsh_core::t!("common.unknown")
        } else {
            trimmed.to_string()
        }
    };
    view()
        .w_full()
        .flex_col()
        .gap(px(14.0))
        .child(step_header(
            nsh_core::t!("auth.onboarding.confirm.title"),
            nsh_core::t!("auth.onboarding.confirm.desc"),
        ))
        .child(
            view()
                .w_full()
                .flex_col()
                .px(px(14.0))
                .py(px(4.0))
                .rounded(px(10.0))
                .bg(move || theme().muted)
                .child(kv_row(
                    nsh_core::t!("auth.onboarding.confirm.username"),
                    display_name,
                ))
                .child(kv_row(
                    nsh_core::t!("auth.onboarding.confirm.theme"),
                    move || selected_theme.get().label(),
                )),
        )
        .child(when(
            move || !error.get().is_empty(),
            move || inline_alert(move || error.get(), || Tone::Danger),
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(button_secondary_state(
                    nsh_core::t!("common.previous"),
                    move || busy.get(),
                    move || {
                        if !busy.get_untracked() {
                            error.set(SharedString::from(""));
                            step.set(3);
                        }
                    },
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            nsh_core::t!("auth.onboarding.confirm.submitting")
                        } else {
                            nsh_core::t!("auth.onboarding.confirm.submit")
                        }
                    },
                    move || busy.get(),
                    on_submit,
                )),
        )
}
