//! 首次启动引导与登录页面。

use nsh_base::theme;
use nsh_core::{AccessibilityCurrent, prelude::*};

use crate::command_ui::{AuthSuccess, ToastState};
use crate::ui::{
    Tone, button_primary_state, button_secondary_state, field_group, inline_alert, kv_row,
    password_field, status_badge, text_field, theme_option, tone_fg,
};
use crate::ui_layout::{
    CONTROL_H, CopyAction, action_group, error_state, loading_state, text_tooltip,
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
        .child(loading_state(nsh_core::t!("auth.checking")).py(px(0.0)))
        .child(
            text(nsh_core::t!("auth.checking_hint"))
                .max_w(px(320.0))
                .text_center()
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

fn track_auth_submit(
    busy: Signal<bool>,
    error: Signal<SharedString>,
    action: AuthSuccess,
    on_submit: impl Fn() + Copy + 'static,
) -> impl Fn() + Copy + 'static {
    let toasts = use_context::<ToastState>();
    if let Some(toasts) = toasts {
        effect(move || {
            if !error.get().is_empty() {
                toasts.take_auth(action);
            }
        });
    }
    move || {
        if busy.get_untracked() {
            return;
        }
        if let Some(toasts) = toasts {
            toasts.expect_auth(action);
        }
        on_submit();
        if let Some(toasts) = toasts
            && !busy.get_untracked()
            && !error.get_untracked().is_empty()
        {
            toasts.take_auth(action);
        }
    }
}

/// Centered login card.
pub fn login_page(ctx: LoginContext, on_submit: impl Fn() + Copy + 'static) -> impl IntoElement {
    let username = ctx.username;
    let password = ctx.password;
    let error = ctx.error;
    let busy = ctx.busy;
    let on_submit = track_auth_submit(busy, error, AuthSuccess::Login, on_submit);
    let signed_out =
        use_context::<ToastState>().is_some_and(|toasts| toasts.take_auth(AuthSuccess::Logout));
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
                                            action_group()
                                                .justify_center()
                                                .child(status_badge(
                                                    nsh_core::t!("chrome4_auth_login_badge"),
                                                    || Tone::Info,
                                                ))
                                                .child(when(
                                                    move || ctx.totp_needed.get(),
                                                    || {
                                                        status_badge(
                                                            nsh_core::t!(
                                                                "chrome6_auth_totp_pending"
                                                            ),
                                                            || Tone::Warning,
                                                        )
                                                        .role(AccessibilityRole::Status)
                                                    },
                                                )),
                                        )
                                        .child(
                                            text(nsh_core::t!("auth.login.title"))
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(
                                            text(nsh_core::t!("auth.login.subtitle"))
                                                .text_center()
                                                .text_size(px(12.0))
                                                .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(when(
                                    move || signed_out,
                                    || {
                                        inline_alert(nsh_core::t!("chrome5_logout_done"), || {
                                            Tone::Success
                                        })
                                        .role(AccessibilityRole::Status)
                                    },
                                ))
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
                                            .label(nsh_core::t!("auth.login.username"))
                                            .disabled(move || busy.get())
                                            .disabled_style(|s| s.opacity(0.6))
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
                                            .label(nsh_core::t!("auth.login.password"))
                                            .disabled(move || busy.get())
                                            .disabled_style(|s| s.opacity(0.6))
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
                                                    .label(nsh_core::t!("auth.login.totp"))
                                                    .auto_focus(true)
                                                    .disabled(move || busy.get())
                                                    .disabled_style(|s| s.opacity(0.6))
                                                    .on_submit(move |_: &str| on_submit()),
                                                    Some(nsh_core::t!("auth.login.totp_hint")),
                                                )
                                            },
                                        ))
                                        .child(when(
                                            move || !error.get().is_empty(),
                                            move || error_state(move || error.get()),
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
                                            .busy(move || busy.get())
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
                                                    .flex_wrap()
                                                    .w_full()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        status_badge(
                                                            nsh_core::t!("auth.login.dev_badge"),
                                                            || Tone::Warning,
                                                        )
                                                        .flex_none(),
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
                                                    .flex_wrap()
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
                                                            move || {
                                                                if busy.get() {
                                                                    nsh_core::t!(
                                                                        "auth.login.submitting"
                                                                    )
                                                                } else {
                                                                    nsh_core::t!(
                                                                        "auth.login.dev_one_click"
                                                                    )
                                                                }
                                                            },
                                                            move || busy.get(),
                                                            move || {
                                                                username.set("admin".to_string());
                                                                password
                                                                    .set("passw0rd!".to_string());
                                                                error.set(SharedString::from(""));
                                                                on_submit();
                                                            },
                                                        )
                                                        .busy(move || busy.get())
                                                        .h(px(CONTROL_H))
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
    let on_submit = track_auth_submit(busy, error, AuthSuccess::Onboarding, on_submit);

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
                    view()
                        .flex_row()
                        .items_center()
                        .child(status_badge(nsh_core::t!("auth.onboarding.badge"), || {
                            Tone::Info
                        })),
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
    const STEP_KEYS: [(&str, u8); 4] = [
        ("auth.onboarding.steps.check", 1),
        ("auth.onboarding.steps.admin", 2),
        ("auth.onboarding.steps.theme", 3),
        ("auth.onboarding.steps.done", 4),
    ];
    let mut badges: Vec<View> = Vec::new();
    let mut bars: Vec<View> = Vec::new();
    for (key, n) in STEP_KEYS {
        badges.push(
            status_badge(nsh_core::t!(key), move || {
                let current = step.get();
                if current > n {
                    Tone::Success
                } else if current == n {
                    Tone::Info
                } else {
                    Tone::Warning
                }
            })
            .accessibility_state(move || AccessibilityState {
                current: (step.get() == n).then_some(AccessibilityCurrent::Step),
                ..Default::default()
            })
            .flex_none(),
        );
        bars.push(view().flex_1().h(px(4.0)).rounded(px(999.0)).bg(move || {
            let current = step.get();
            if current > n {
                tone_fg(Tone::Success)
            } else if current == n {
                tone_fg(Tone::Info)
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
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(badges),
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

/// Mirrors the backend `validate_username`: ASCII letters, digits, `_` or `-`,
/// 3-32 bytes. Byte length and char length agree for this character set.
fn valid_onboarding_username(name: &str) -> bool {
    let bytes = name.as_bytes();
    (3..=32).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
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
    let service = computed(move || {
        if checking.get() {
            ("auth.onboarding.check.checking", Tone::Info)
        } else if health_error.with(Option::is_some) {
            ("auth.onboarding.check.offline", Tone::Danger)
        } else {
            health.with(|data| match data.as_ref().map(|h| h.status.as_str()) {
                Some("ok") => ("auth.onboarding.check.healthy", Tone::Success),
                Some("degraded") => ("auth.onboarding.check.degraded", Tone::Warning),
                Some(_) => ("common.unknown", Tone::Muted),
                None => ("chrome6_onboarding_check_pending", Tone::Warning),
            })
        }
    });
    let database = computed(move || {
        if checking.get() {
            ("auth.onboarding.check.db_checking", Tone::Info)
        } else {
            health.with(|data| match data.as_ref().map(|h| h.database.as_str()) {
                Some("ok") => ("auth.onboarding.check.db_ok", Tone::Success),
                Some("error") => ("auth.onboarding.check.db_error", Tone::Danger),
                _ => ("common.unknown", Tone::Muted),
            })
        }
    });
    let version = computed(move || health.with(|data| data.as_ref().map(|h| h.version.clone())));
    let copy = CopyAction::new();
    let ready = move || health.with(Option::is_some);
    let degraded = move || {
        health.with(|data| {
            data.as_ref()
                .is_some_and(|h| h.status != "ok" || h.database != "ok")
        })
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
                        .child(status_badge(
                            move || nsh_core::t!(service.get().0),
                            move || service.get().1,
                        )),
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
                        .child(status_badge(
                            move || nsh_core::t!(database.get().0),
                            move || database.get().1,
                        )),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            kv_row(nsh_core::t!("auth.onboarding.check.version"), move || {
                                version
                                    .get()
                                    .unwrap_or_else(|| nsh_core::t!("common.unknown"))
                            })
                            .flex_1()
                            .min_w(px(0.0))
                            .tooltip(text_tooltip(move || version.get().unwrap_or_default())),
                        )
                        .child(when(
                            move || {
                                !checking.get()
                                    && version
                                        .with(|v| v.as_ref().is_some_and(|text| !text.is_empty()))
                            },
                            move || {
                                copy.button(nsh_core::t!("chrome5_copy_version"), move || {
                                    version.get_untracked()
                                })
                            },
                        )),
                )
                .child(copy.feedback()),
        )
        .child(when(
            move || health_error.get().is_some(),
            move || {
                error_state(move || {
                    nsh_core::t!(
                        "auth.onboarding.check.failed",
                        detail = health_error
                            .get()
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                    )
                })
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
                .child(
                    button_secondary_state(
                        move || {
                            if checking.get() {
                                nsh_core::t!("auth.onboarding.check.checking")
                            } else {
                                nsh_core::t!("auth.onboarding.check.retry")
                            }
                        },
                        move || checking.get(),
                        on_check_health,
                    )
                    .busy(move || checking.get()),
                )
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
    let next = move || {
        if !valid_onboarding_username(username.get_untracked().trim()) {
            error.set(SharedString::from(nsh_core::t!(
                "settings.users_error_username"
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
        clear_error();
        step.set(3);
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
            )
            .label(nsh_core::t!("auth.onboarding.admin.username"))
            .on_submit(move |_: &str| next()),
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
            )
            .label(nsh_core::t!("auth.onboarding.admin.password"))
            .on_submit(move |_: &str| next()),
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
            )
            .label(nsh_core::t!("auth.onboarding.admin.confirm"))
            .on_submit(move |_: &str| next()),
            None,
        ))
        .child(when(
            move || !error.get().is_empty(),
            move || error_state(move || error.get()),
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
                    next,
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
            view()
                .w_full()
                .flex_row()
                .items_center()
                .child(status_badge(
                    move || {
                        nsh_core::t!(
                            "auth.onboarding.theme.current",
                            theme = selected_theme.get().label()
                        )
                    },
                    || Tone::Info,
                )),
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
                .child(
                    kv_row(
                        nsh_core::t!("auth.onboarding.confirm.username"),
                        display_name,
                    )
                    .tooltip(text_tooltip(display_name)),
                )
                .child(
                    action_group()
                        .w_full()
                        .justify_between()
                        .py(px(6.0))
                        .child(
                            text(nsh_core::t!("auth.onboarding.confirm.theme"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(status_badge(
                            move || selected_theme.get().label(),
                            || Tone::Info,
                        )),
                ),
        )
        .child(when(
            move || !error.get().is_empty(),
            move || error_state(move || error.get()),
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
                .child(
                    button_primary_state(
                        move || {
                            if busy.get() {
                                nsh_core::t!("auth.onboarding.confirm.submitting")
                            } else {
                                nsh_core::t!("auth.onboarding.confirm.submit")
                            }
                        },
                        move || busy.get(),
                        on_submit,
                    )
                    .busy(move || busy.get()),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn onboarding_username_matches_backend_validation() {
        assert!(valid_onboarding_username("admin"));
        assert!(valid_onboarding_username("a_1-b"));
        assert!(valid_onboarding_username(&"a".repeat(32)));
        assert!(!valid_onboarding_username("ab"));
        assert!(!valid_onboarding_username(&"a".repeat(33)));
        assert!(!valid_onboarding_username("中文名"));
        assert!(!valid_onboarding_username("bad name"));
        assert!(!valid_onboarding_username("user@example"));
        assert!(!valid_onboarding_username(""));
    }

    thread_local! {
        static ADMIN_STEP_LABELS: std::cell::RefCell<Option<(String, String)>> =
            const { std::cell::RefCell::new(None) };
    }

    #[component]
    fn AdminStepSurface() -> impl IntoElement {
        let username = signal("中文名".to_string());
        let password = signal("Str0ng-pass".to_string());
        let confirm = signal("Str0ng-pass".to_string());
        let error = signal(SharedString::from(""));
        let step = signal(2_u8);
        ADMIN_STEP_LABELS.with(|cell| {
            *cell.borrow_mut() = Some((
                nsh_core::t!("common.next").to_string(),
                nsh_core::t!("settings.users_error_username").to_string(),
            ))
        });
        view()
            .child(step_admin(username, password, confirm, error, step))
            .child(when(move || step.get() == 3, || text("Theme step")))
    }

    fn node_for(items: &[MountItem], label: &str) -> nsh_core::NodeId {
        items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.ends_with(label) => Some(*id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {label}"))
    }

    fn press(
        core: &mut Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> Vec<MountItem> {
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
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    #[component]
    fn HealthCheckSurface() -> impl IntoElement {
        let health = signal(None);
        let error = signal(None);
        let checking = signal(false);
        view()
            .child(step_check(
                health,
                error,
                checking,
                move || checking.set(true),
                signal(1),
            ))
            .child(text("fail check").on_press(move || {
                error.set(Some("connection lost".into()));
                checking.set(false);
            }))
    }

    #[test]
    fn onboarding_health_check_distinguishes_pending_and_failed() {
        let size = Size::new(Points(360.), Points(640.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<HealthCheckSurface>(|| ()));
        let initial = core.commit().unwrap().items;
        node_for(&initial, "chrome6_onboarding_check_pending");
        let checking = press(&mut core, &initial, "auth.onboarding.check.retry");
        node_for(&checking, "auth.onboarding.check.checking");
        let failed = press(&mut core, &initial, "fail check");
        node_for(&failed, "auth.onboarding.check.offline");
        node_for(&failed, "chrome2_error");
    }

    #[test]
    fn onboarding_step_admin_rejects_username_backend_would_reject() {
        let size = Size::new(Points(1280.), Points(800.));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<AdminStepSurface>(|| ()));
        let init = core.commit().unwrap().items;
        let (next_label, error_label) =
            ADMIN_STEP_LABELS.with(|cell| cell.borrow().clone().unwrap());
        let has_text = |items: &[MountItem], needle: &str| {
            items.iter().any(|item| match item {
                MountItem::Text { text, .. } => text.text.contains(needle),
                _ => false,
            })
        };
        assert!(!has_text(&init, &error_label));

        let after_invalid = press(&mut core, &init, &next_label);
        assert!(has_text(&after_invalid, &error_label));

        let username_input = init
            .iter()
            .find_map(|item| match item {
                MountItem::Create { id, .. } if core.listens(*id, EventKind::ChangeText) => {
                    Some(*id)
                }
                _ => None,
            })
            .expect("username input");
        core.component_event(
            username_input,
            EventKind::ChangeText,
            &EventPayload::Text {
                text: "admin".into(),
                count: 1,
            },
        );
        core.component_event(
            username_input,
            EventKind::SubmitEditing,
            &EventPayload::Text {
                text: "admin".into(),
                count: 1,
            },
        );
        let after_valid = core.commit().unwrap().items;
        assert!(has_text(&after_valid, "Theme step"));
        assert!(!has_text(&after_valid, &error_label));
    }
}
