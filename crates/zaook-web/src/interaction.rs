//! Shared NSH controls for the shell, sign-in and personal settings.
use nsh_base::{OtpInputApi, ScrollbarLook, ScrollbarMode, ScrollbarTheme, theme};
use nsh_core::{keymap::Keystroke, platform::Os, prelude::*, storage::Storage, t};

use crate::{
    pages::theme_settings::{apply_tokens, load_config},
    ui::{Tone, button_secondary, inline_alert},
};

/// 按本机主题配置刷新滚动条与主题 Token；App 启动与主题设置保存时都会调用。
pub(super) fn configure_scrollbars() {
    let cfg = load_config();
    apply_tokens(&cfg);
    let mut vertical = ScrollbarLook::default();
    vertical.class = Some("absolute top-0 bottom-0 right-0 w-2 p-px".into());
    vertical.thumb_class = Some(
        "w-full rounded-full bg-muted-foreground/40 hover:bg-muted-foreground/75 active:bg-primary"
            .into(),
    );
    let mut horizontal = ScrollbarLook::default();
    horizontal.class = Some("absolute left-0 right-0 bottom-0 h-2 p-px".into());
    horizontal.thumb_class = Some(
        "h-full rounded-full bg-muted-foreground/40 hover:bg-muted-foreground/75 active:bg-primary"
            .into(),
    );
    let mut bars = ScrollbarTheme::default();
    bars.mode = match cfg.scrollbar_mode.as_str() {
        "scrolling" => ScrollbarMode::Scrolling,
        "always" => ScrollbarMode::Always,
        _ => ScrollbarMode::Hover,
    };
    bars.min_thumb_length = px(cfg.scrollbar_min_thumb as f32);
    bars.vertical = Some(vertical);
    bars.horizontal = Some(horizontal);
    nsh_base::set_scrollbar_theme(Some(bars));
}

const OTP_LENGTH: u32 = 6;

pub(super) fn valid_code(value: &str) -> bool {
    value.len() == OTP_LENGTH as usize && value.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn otp(
    label: String,
    code: Signal<String>,
    busy: Signal<bool>,
    clear_error: impl Fn() + 'static,
    submit: impl Fn() + 'static,
) -> impl IntoElement {
    let field = component_ref::<nsh_base::OtpInput>();
    let focused = signal(false);
    let submit = std::rc::Rc::new(submit);
    effect(move || {
        if !busy.get() {
            nsh_core::element::after_render(move || {
                if let Some(api) = field.api::<OtpInputApi>() {
                    api.focus();
                }
            });
        }
    });
    effect(move || {
        if focused.get() && !busy.get() {
            let submit = submit.clone();
            on_key_with(
                "enter",
                KeyOptions {
                    when: nsh_core::keymap::When::Always,
                    over_focused: nsh_core::keymap::OverFocused::Always,
                    ..Default::default()
                },
                move |_| submit(),
            );
        }
    });
    nsh_base::otp_input().component_ref(&field)
        .length(OTP_LENGTH).groups(2u32).accessibility_label(label)
        .value(move || Some(SharedString::from(code.get())))
        .disabled(busy)
        .gap(px(12.0)).max_w_full().flex_row().items_center()
        .group_class("flex-row gap-1")
        .cell_class("w-8 h-10 items-center justify-center rounded-md border border-border bg-background text-base font-semibold text-foreground data-filled:bg-muted/50 focus:border-primary disabled:opacity-60")
        .caret_class("h-5 w-0.5 bg-primary")
        .on_focus(move || focused.set(true))
        .on_blur(move || focused.set(false))
        .on_change(move |value: &SharedString| {
            clear_error();
            code.set(value.to_string());
        })
}

const PALETTE_KEY: &str = "zaook.shortcuts.palette";
const DEFAULT_KEY: &str = "mod+k";

#[derive(Clone, Copy)]
pub(super) struct PaletteShortcut(pub Signal<SharedString>);

// Use exactly the parser and platform rules on_key_with uses. A bare letter
// here would steal input from every form, editor and terminal.
fn allowed(value: &str, platform: Os, apple: bool) -> bool {
    if value.is_empty() {
        return true;
    }
    let Ok(stroke) = Keystroke::parse_with(value, apple) else {
        return false;
    };
    let m = stroke.modifiers;
    (m.ctrl || m.cmd || m.alt)
        && stroke.reserved(platform).is_none()
        && ![
            "mod+s",
            "mod+plus",
            "mod+shift+plus",
            "mod+-",
            "mod+0",
            "ctrl+f",
            "ctrl+shift+r",
            "mod+c",
            "mod+x",
            "mod+v",
            "mod+a",
            "mod+z",
            "mod+shift+z",
            "mod+y",
            "mod+w",
            "mod+t",
            "mod+r",
        ]
        .iter()
        .any(|key| Keystroke::parse_with(key, apple) == Ok(stroke))
}

impl PaletteShortcut {
    pub(super) fn install() -> Self {
        let value = Storage::get_item(PALETTE_KEY)
            .filter(|v| allowed(v, os(), apple_keys()))
            .unwrap_or_else(|| DEFAULT_KEY.to_owned());
        let shortcut = Self(signal(value.into()));
        provide_context(shortcut);
        shortcut
    }
}

pub(super) fn shortcut_settings() -> View {
    let PaletteShortcut(current) = use_context().expect("shell provides the palette shortcut");
    let error = signal(None::<String>);
    let save = move |key: &SharedString| {
        if !allowed(key, os(), apple_keys()) {
            error.set(Some(t!("command_palette.invalid_key")));
        } else if Storage::set_item(PALETTE_KEY, key.to_string()).is_err() {
            error.set(Some(t!("command_palette.save_failed")));
        } else {
            error.set(None);
            current.set(key.clone());
        }
    };
    view().w_full().min_w(px(0.0)).flex_col().gap(px(6.0)).mt(px(6.0)).pt(px(12.0))
        .border_t_1().border_color(move || theme().border)
        .child(text(t!("command_palette.open")).font_weight(FontWeight::MEDIUM).text_size(px(13.0)).text_color(move || theme().foreground))
        .child(crate::ui_layout::action_group()
            .child(nsh_base::shortcut_input().accessibility_label(t!("command_palette.open"))
                .value(move || Some(current.get()))
                .placeholder(t!("command_palette.unbound"))
                .app_class("h-8 min-w-[144px] justify-center items-center rounded-md border border-border bg-background px-3 text-sm text-foreground focus:border-primary data-empty:text-muted-foreground")
                .on_change(save))
            .child(button_secondary(t!("command_palette.reset_key"), move || save(&DEFAULT_KEY.into()))))
        .child(text(t!("command_palette.key_hint")).text_size(px(12.0)).text_color(move || theme().muted_foreground))
        .child(when(move || error.with(Option::is_some), move || inline_alert(move || error.get().unwrap_or_default(), || Tone::Warning)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_codes_as_six_ascii_characters() {
        assert!(valid_code("001293"));
        for code in ["", "01234", "1234567", "12345a", "１２３４５６", "12 345"] {
            assert!(!valid_code(code));
        }
    }

    #[test]
    fn palette_respects_editing_system_and_page_shortcuts() {
        for key in ["", "mod+k", "ctrl+shift+j"] {
            assert!(allowed(key, Os::Web, false));
        }
        for key in [
            "k",
            "shift+a",
            "enter",
            "ctrl+s",
            "ctrl+f",
            "ctrl+shift+r",
            "ctrl+v",
            "bogus+foo",
        ] {
            assert!(!allowed(key, Os::Web, false));
        }
        assert!(!allowed("cmd+s", Os::Web, true));
        assert!(!allowed("cmd+q", Os::MacOs, true));
        assert!(!allowed("alt+f4", Os::Windows, false));
    }
}
