//! 界面主题系统（P2-10）：主题风格、主题色、布局、圆角与透明度、图标背景、配置导入导出。
//!
//! 配置通过 NSH Storage 持久化；`interaction::configure_scrollbars()` 在应用启动时
//! 读取同一份配置并即时应用到滚动条与主题 Token。

use std::{cell::RefCell, rc::Rc};

use nsh_base::{
    ColorPickerEvent, SliderValue, accordion, accordion_header, accordion_item, accordion_panel,
    accordion_trigger, color_field, color_picker, slider, tab, tabs, theme,
};
use nsh_core::{prelude::*, storage::Storage, t};
use serde::{Deserialize, Serialize};

use crate::{
    ThemeMode,
    command_ui::bridge_message_tone,
    icons::{Icon, ui_icon},
    ui::{
        self, ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, card, field_group, inline_alert, modal_frame, status_badge,
        text_field,
    },
    ui_layout::{self, action_group, form_cell, form_grid},
};

const THEME_KEY: &str = "zaook.ui.theme_config";
const SCHEMA: u32 = 1;

thread_local! {
    /// 避免 App 每次重绘都重复下发相同的主题 Token。
    static LAST_TOKENS: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// 主题配置：字段与宝塔「界面设置」清单一一对应，全部保存在本机 Storage。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ThemeConfig {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_style")]
    pub style: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_custom_primary")]
    pub custom_primary: String,
    #[serde(default = "default_home_status_style")]
    pub home_status_style: String,
    #[serde(default = "default_home_status_font_size")]
    pub home_status_font_size: u32,
    #[serde(default = "default_scrollbar_mode")]
    pub scrollbar_mode: String,
    #[serde(default = "default_scrollbar_min_thumb")]
    pub scrollbar_min_thumb: u32,
    #[serde(default = "default_radius")]
    pub radius: String,
    #[serde(default = "default_container_width")]
    pub container_width: String,
    #[serde(default = "default_fixed_width")]
    pub fixed_width: u32,
    #[serde(default = "default_sidebar_color")]
    pub sidebar_color: String,
    #[serde(default = "default_sidebar_opacity")]
    pub sidebar_opacity: u32,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u32,
    #[serde(default = "default_bg_opacity")]
    pub bg_opacity: u32,
    #[serde(default = "default_content_opacity")]
    pub content_opacity: u32,
    #[serde(default = "default_shadow_color")]
    pub shadow_color: String,
    #[serde(default = "default_shadow_opacity")]
    pub shadow_opacity: u32,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub favicon_url: String,
    #[serde(default)]
    pub login_logo_url: String,
    #[serde(default)]
    pub login_bg_url: String,
    #[serde(default = "default_login_bg_opacity")]
    pub login_bg_opacity: u32,
    #[serde(default)]
    pub panel_bg_url: String,
    #[serde(default = "default_panel_bg_opacity")]
    pub panel_bg_opacity: u32,
}

fn default_schema() -> u32 {
    SCHEMA
}
fn default_mode() -> String {
    "system".into()
}
fn default_style() -> String {
    "default".into()
}
fn default_accent() -> String {
    "baota-green".into()
}
fn default_custom_primary() -> String {
    "#20a53a".into()
}
fn default_home_status_style() -> String {
    "card".into()
}
fn default_home_status_font_size() -> u32 {
    12
}
fn default_scrollbar_mode() -> String {
    "hover".into()
}
fn default_scrollbar_min_thumb() -> u32 {
    32
}
fn default_radius() -> String {
    "default".into()
}
fn default_container_width() -> String {
    "full".into()
}
fn default_fixed_width() -> u32 {
    1280
}
fn default_sidebar_color() -> String {
    "#fafafa".into()
}
fn default_sidebar_opacity() -> u32 {
    100
}
fn default_sidebar_width() -> u32 {
    208
}
fn default_bg_opacity() -> u32 {
    100
}
fn default_content_opacity() -> u32 {
    100
}
fn default_shadow_color() -> String {
    "#0f172a".into()
}
fn default_shadow_opacity() -> u32 {
    12
}
fn default_login_bg_opacity() -> u32 {
    100
}
fn default_panel_bg_opacity() -> u32 {
    100
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            mode: default_mode(),
            style: default_style(),
            accent: default_accent(),
            custom_primary: default_custom_primary(),
            home_status_style: default_home_status_style(),
            home_status_font_size: default_home_status_font_size(),
            scrollbar_mode: default_scrollbar_mode(),
            scrollbar_min_thumb: default_scrollbar_min_thumb(),
            radius: default_radius(),
            container_width: default_container_width(),
            fixed_width: default_fixed_width(),
            sidebar_color: default_sidebar_color(),
            sidebar_opacity: default_sidebar_opacity(),
            sidebar_width: default_sidebar_width(),
            bg_opacity: default_bg_opacity(),
            content_opacity: default_content_opacity(),
            shadow_color: default_shadow_color(),
            shadow_opacity: default_shadow_opacity(),
            logo_url: String::new(),
            favicon_url: String::new(),
            login_logo_url: String::new(),
            login_bg_url: String::new(),
            login_bg_opacity: default_login_bg_opacity(),
            panel_bg_url: String::new(),
            panel_bg_opacity: default_panel_bg_opacity(),
        }
    }
}

const ACCENTS: [(&str, &str); 8] = [
    ("baota-green", "#20a53a"),
    ("forest-green", "#15803d"),
    ("emerald-green", "#059669"),
    ("violet", "#7c3aed"),
    ("sky-blue", "#0284c7"),
    ("sakura-pink", "#db2777"),
    ("dark-gold", "#b45309"),
    ("custom", ""),
];

const RADII: [(&str, &str); 5] = [
    ("square", "0rem"),
    ("default", "0.625rem"),
    ("small", "0.25rem"),
    ("medium", "0.5rem"),
    ("large", "0.875rem"),
];

fn is_hex(v: &str) -> bool {
    v.starts_with('#') && v.len() == 7 && v[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_url(v: &str) -> bool {
    v.is_empty()
        || (["http://", "https://"].iter().any(|s| v.starts_with(s))
            && !v.contains(char::is_whitespace)
            && v.len() <= 512)
}

fn accepts(v: &str, allowed: &[&str]) -> bool {
    allowed.contains(&v)
}

fn rgba(hex: &str, alpha: u32) -> String {
    let hex = hex.trim_start_matches('#');
    let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(255);
    let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(255);
    let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(255);
    format!("rgba({r}, {g}, {b}, {:.2})", alpha as f32 / 100.0)
}

/// 主色上文字的对比色：按相对亮度选择浅色或深色。
fn foreground_for(hex: &str) -> &'static str {
    let hex = hex.trim_start_matches('#');
    let channel = |from: usize| -> f32 {
        u8::from_str_radix(&hex[from..from + 2], 16).unwrap_or(0) as f32 / 255.0
    };
    let (r, g, b) = (channel(0), channel(2), channel(4));
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luma > 0.62 { "#111827" } else { "#ffffff" }
}

fn primary_of(cfg: &ThemeConfig) -> String {
    let preset = ACCENTS
        .iter()
        .find(|(k, _)| *k == cfg.accent)
        .map(|(_, v)| *v);
    match (cfg.accent.as_str(), preset) {
        ("custom", _) => cfg.custom_primary.clone(),
        (_, Some(hex)) if !hex.is_empty() => hex.to_string(),
        _ => default_custom_primary(),
    }
}

/// 严格校验导入/编辑后的配置，返回清晰的错误说明（字段名）。
pub(crate) fn validate(cfg: &ThemeConfig) -> Result<(), String> {
    if cfg.schema != SCHEMA {
        return Err(t!("ui_theme.invalid_schema"));
    }
    let check_choice = |field: &str, v: &str, allowed: &[&str]| -> Result<(), String> {
        if accepts(v, allowed) {
            Ok(())
        } else {
            Err(t!("ui_theme.invalid_field", field = field))
        }
    };
    let check_range = |field: &str, v: u32, lo: u32, hi: u32| -> Result<(), String> {
        if (lo..=hi).contains(&v) {
            Ok(())
        } else {
            Err(t!("ui_theme.invalid_field", field = field))
        }
    };
    let check_hex = |field: &str, v: &str| -> Result<(), String> {
        if is_hex(v) {
            Ok(())
        } else {
            Err(t!("ui_theme.invalid_field", field = field))
        }
    };
    let check_url = |field: &str, v: &str| -> Result<(), String> {
        if is_url(v) {
            Ok(())
        } else {
            Err(t!("ui_theme.invalid_field", field = field))
        }
    };
    check_choice("mode", &cfg.mode, &["system", "light", "dark"])?;
    check_choice("style", &cfg.style, &["default", "compact", "flat"])?;
    check_choice(
        "accent",
        &cfg.accent,
        &ACCENTS.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
    )?;
    check_hex("custom_primary", &cfg.custom_primary)?;
    check_choice(
        "home_status_style",
        &cfg.home_status_style,
        &["card", "classic"],
    )?;
    check_range("home_status_font_size", cfg.home_status_font_size, 11, 20)?;
    check_choice(
        "scrollbar_mode",
        &cfg.scrollbar_mode,
        &["scrolling", "hover", "always"],
    )?;
    check_range("scrollbar_min_thumb", cfg.scrollbar_min_thumb, 16, 96)?;
    check_choice(
        "radius",
        &cfg.radius,
        &RADII.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
    )?;
    check_choice("container_width", &cfg.container_width, &["full", "fixed"])?;
    check_range("fixed_width", cfg.fixed_width, 960, 1920)?;
    check_hex("sidebar_color", &cfg.sidebar_color)?;
    check_range("sidebar_opacity", cfg.sidebar_opacity, 0, 100)?;
    check_range("sidebar_width", cfg.sidebar_width, 180, 280)?;
    check_range("bg_opacity", cfg.bg_opacity, 0, 100)?;
    check_range("content_opacity", cfg.content_opacity, 50, 100)?;
    check_hex("shadow_color", &cfg.shadow_color)?;
    check_range("shadow_opacity", cfg.shadow_opacity, 0, 100)?;
    check_url("logo_url", &cfg.logo_url)?;
    check_url("favicon_url", &cfg.favicon_url)?;
    check_url("login_logo_url", &cfg.login_logo_url)?;
    check_url("login_bg_url", &cfg.login_bg_url)?;
    check_range("login_bg_opacity", cfg.login_bg_opacity, 0, 100)?;
    check_url("panel_bg_url", &cfg.panel_bg_url)?;
    check_range("panel_bg_opacity", cfg.panel_bg_opacity, 0, 100)?;
    Ok(())
}

pub(crate) fn load_config() -> ThemeConfig {
    Storage::get_item(THEME_KEY)
        .and_then(|raw| serde_json::from_str::<ThemeConfig>(&raw).ok())
        .filter(|cfg| validate(cfg).is_ok())
        .unwrap_or_default()
}

pub(crate) fn save_config(cfg: &ThemeConfig) -> Result<(), String> {
    validate(cfg)?;
    let json = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
    Storage::set_item(THEME_KEY, json).map_err(|_| t!("ui_theme.storage_error"))
}

/// 解析导入的 JSON：格式与字段都必须合法，失败时给出可读原因。
pub(crate) fn parse_import(raw: &str) -> Result<ThemeConfig, String> {
    let cfg: ThemeConfig = serde_json::from_str(raw)
        .map_err(|e| t!("ui_theme.invalid_json", detail = e.to_string()))?;
    validate(&cfg)?;
    Ok(cfg)
}

/// 由配置生成 NSH 主题 Token JSON（shadcn cssVars 格式）。
pub(crate) fn theme_tokens_json(cfg: &ThemeConfig) -> String {
    let primary = primary_of(cfg);
    let fg = foreground_for(&primary);
    let radius = RADII
        .iter()
        .find(|(k, _)| *k == cfg.radius)
        .map(|(_, v)| *v)
        .unwrap_or("0.625rem");
    let bg_light = rgba("#ffffff", cfg.bg_opacity);
    let bg_dark = rgba("#18181b", cfg.bg_opacity);
    let card_light = rgba("#ffffff", cfg.content_opacity);
    let card_dark = rgba("#27272a", cfg.content_opacity);
    let sidebar = rgba(&cfg.sidebar_color, cfg.sidebar_opacity);
    let shadow = rgba(&cfg.shadow_color, cfg.shadow_opacity);
    let radius = if cfg.style == "flat" { "0rem" } else { radius };
    format!(
        r#"{{"cssVars":{{"theme":{{"radius":"{radius}"}},"light":{{"primary":"{primary}","primary-foreground":"{fg}","ring":"{primary}","sidebar-primary":"{primary}","sidebar-primary-foreground":"{fg}","sidebar-ring":"{primary}","background":"{bg_light}","card":"{card_light}","sidebar":"{sidebar}","zaook-shadow":"{shadow}"}},"dark":{{"primary":"{primary}","primary-foreground":"{fg}","ring":"{primary}","sidebar-primary":"{primary}","sidebar-primary-foreground":"{fg}","sidebar-ring":"{primary}","background":"{bg_dark}","card":"{card_dark}","zaook-shadow":"{shadow}"}}}}}}"#
    )
}

/// 应用 Token（幂等），由 `configure_scrollbars()` 在启动与保存时调用。
pub(crate) fn apply_tokens(cfg: &ThemeConfig) {
    let json = theme_tokens_json(cfg);
    let changed = LAST_TOKENS.with(|last| {
        if last.borrow().as_ref() == Some(&json) {
            false
        } else {
            *last.borrow_mut() = Some(json.clone());
            true
        }
    });
    if changed && let Ok(tokens) = nsh_base::tokens_of(Some(&json)) {
        set_tokens(tokens);
    }
}

/// 保存后立即生效：主题模式 + Token + 滚动条。
pub(crate) fn apply_config(cfg: &ThemeConfig) {
    ThemeMode::parse(&cfg.mode).apply();
    apply_tokens(cfg);
    crate::interaction::configure_scrollbars();
}

pub(crate) fn container_max_width() -> Option<f32> {
    let cfg = load_config();
    (cfg.container_width == "fixed").then_some(cfg.fixed_width as f32)
}

pub(crate) fn side_nav_width() -> f32 {
    load_config().sidebar_width as f32
}

pub(crate) fn panel_radius() -> f32 {
    match load_config().radius.as_str() {
        "square" => 0.0,
        "small" => 4.0,
        "medium" => 8.0,
        "large" => 14.0,
        _ => ui_layout::PANEL_RADIUS,
    }
}

pub(crate) fn home_status_style() -> String {
    load_config().home_status_style
}

pub(crate) fn home_status_font_size() -> f32 {
    load_config().home_status_font_size as f32
}

fn label(text: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    ui_layout::td(text)
}

fn field_signal(cfg: Signal<ThemeConfig>, get: fn(&ThemeConfig) -> String) -> Signal<String> {
    let out = signal(get(&cfg.get_untracked()));
    let target = out;
    effect(move || target.set(get(&cfg.get())));
    out
}

fn section_row(label_text: String, control: impl IntoElement, hint: Option<String>) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .py(px(4.0))
        .child(
            text(label_text)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
        .child({
            let mut row = view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(control);
            if let Some(hint) = hint {
                row = row.child(
                    text(hint)
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                );
            }
            row
        })
}

fn select_field(
    name: String,
    value: impl Fn() -> String + Copy + 'static,
    entries: Vec<(&'static str, String)>,
    on_change: impl Fn(String) + 'static,
) -> View {
    let items: Vec<nsh_base::SelectItem> = entries
        .iter()
        .map(|(k, title)| nsh_base::SelectItem::new(*k, title.clone()))
        .collect();
    let titles = items.clone();
    let trigger = view()
        .w(px(168.0))
        .h(px(30.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .child(label(move || {
            let v = value();
            titles
                .iter()
                .find(|item| item.value.as_ref() == v.as_str())
                .map(|item| item.title.to_string())
                .unwrap_or(v)
        }))
        .child(ui_icon(Icon::ChevronDown, 14.0).text_color(move || theme().muted_foreground));
    view().w(px(168.0)).child(
        nsh_base::select()
            .w_full()
            .accessibility_label(name)
            .items(items)
            .trigger(trigger)
            .popup_class("rounded-md border border-border bg-card p-1")
            .item_class("rounded-md px-2 py-1.5 hover:bg-accent focus:bg-accent selected:bg-muted")
            .value(value)
            .on_change(move |picked: &Option<SharedString>| {
                if let Some(next) = picked {
                    on_change(next.to_string());
                }
            }),
    )
}

fn slider_row(
    name: String,
    value: impl Fn() -> u32 + Copy + 'static,
    min: f64,
    max: f64,
    step: f64,
    fmt: impl Fn(u32) -> String + 'static,
    on_change: impl Fn(u32) + 'static,
) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .flex_wrap()
        .child(
            text(name.clone())
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
        .child(
            slider()
                .min(min)
                .max(max)
                .step(step)
                .value(move || SliderValue::Single(value() as f64))
                .accessibility_label(Some(SharedString::from(name.clone())))
                .on_change(move |v: &SliderValue| {
                    on_change(v.start().clamp(min, max) as u32);
                })
                .track_style(|s| s.w(px(160.0)).h(px(20.0)).justify_center())
                .indicator_style(|s| s.h(px(4.0)).rounded_full())
                .thumb_style(|s| s.size(px(14.0)).rounded_full()),
        )
        .child(
            text(move || fmt(value()))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
}

fn color_row(
    name: String,
    value: impl Fn() -> String + Copy + 'static,
    on_change: impl Fn(String) + 'static,
) -> View {
    let picker_value = value;
    let picker_set = Rc::new(on_change);
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(name.clone())
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
        .child(
            color_picker()
                .value(move || {
                    Hsla::parse_hex(&picker_value())
                        .ok()
                        .or_else(|| Hsla::parse_hex("#20a53a").ok())
                })
                .on_change(move |event: &ColorPickerEvent| {
                    if let ColorPickerEvent::Change(_, formatted) = event {
                        let text = formatted.to_string();
                        if is_hex(&text) {
                            (picker_set)(text);
                        }
                    }
                })
                .child(view().flex_row().items_center().gap(px(6.0)).child(
                    color_field()
                        .accessibility_label(Some(SharedString::from(name.clone())))
                        .placeholder("#20a53a")
                        .app_class(
                            "h-8 w-28 rounded-md border border-border bg-background px-2 text-xs text-foreground",
                        ),
                )),
        )
}

fn accordion_group(
    expanded: Signal<Vec<SharedString>>,
    key: &'static str,
    title: String,
    content: View,
) -> impl IntoElement {
    let value = SharedString::from(key);
    let key_value = value.clone();
    let opened = move || expanded.with(|v| v.contains(&key_value));
    accordion_item()
        .value(value.clone())
        .child(
            accordion_header().child(
                accordion_trigger()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().muted.opacity(0.35))
                    .hover(|s| s.opacity(0.85))
                    .child(
                        text(title)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                    )
                    .child(
                        text(move || if opened() { "−" } else { "+" })
                            .text_size(px(14.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            ),
        )
        .child(
            accordion_panel().reveal(true).child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .pt(px(8.0))
                    .child(content),
            ),
        )
}

fn tab_button(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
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

fn accent_title(key: &str) -> String {
    match key {
        "baota-green" => t!("ui_theme.accent_baota_green"),
        "forest-green" => t!("ui_theme.accent_forest_green"),
        "emerald-green" => t!("ui_theme.accent_emerald_green"),
        "violet" => t!("ui_theme.accent_violet"),
        "sky-blue" => t!("ui_theme.accent_sky_blue"),
        "sakura-pink" => t!("ui_theme.accent_sakura_pink"),
        "dark-gold" => t!("ui_theme.accent_dark_gold"),
        _ => t!("ui_theme.accent_custom"),
    }
}

fn download_json(cfg: &ThemeConfig) {
    #[cfg(target_arch = "wasm32")]
    {
        let json = serde_json::to_string_pretty(cfg).unwrap_or_default();
        let mut encoded = String::with_capacity(json.len());
        for b in json.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                encoded.push(b as char);
            } else {
                use std::fmt::Write;
                let _ = write!(encoded, "%{b:02X}");
            }
        }
        if let Some(win) = web_sys::window() {
            let url = format!("data:application/json;charset=utf-8,{encoded}");
            let _ = win.open_with_url_and_target(&url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = cfg;
    }
}

/// 外观主题设置卡片：6 个原生 tabs 分组 + accordion 折叠小节。
#[allow(clippy::too_many_arguments)]
pub(super) fn ui_theme_card(
    theme_mode: Signal<ThemeMode>,
    saving: Signal<bool>,
    save_msg: Signal<SharedString>,
    save_is_error: Signal<bool>,
    on_save_theme: impl Fn(ThemeMode) + Copy + 'static,
) -> View {
    let cfg = signal(load_config());
    let tab = signal(0_usize);
    let expanded = signal(vec![
        SharedString::from("style"),
        SharedString::from("accent"),
    ]);
    let import_text = signal(String::new());
    let export_text = signal(String::new());
    let reset_open = signal(false);
    let notice = signal(None::<(SharedString, Tone)>);
    bridge_message_tone(notice);

    let commit = move |next: ThemeConfig| {
        if let Err(error) = save_config(&next) {
            notice.set(Some((error.into(), Tone::Danger)));
            return;
        }
        let previous = theme_mode.get_untracked();
        cfg.set(next.clone());
        apply_config(&next);
        let mode = ThemeMode::parse(&next.mode);
        if mode != previous {
            on_save_theme(mode);
        }
        notice.set(Some((t!("ui_theme.saved").into(), Tone::Success)));
    };

    let content = dynamic(move || match tab.get() {
        0 => {
            let mut form = view().w_full().min_w(px(0.0)).flex_col().gap(px(8.0));
            form = form.child(section_row(
                t!("ui_theme.mode"),
                select_field(
                    t!("ui_theme.mode"),
                    move || cfg.with(|c| c.mode.clone()),
                    vec![
                        ("system", t!("ui_theme.mode_system")),
                        ("light", t!("ui_theme.mode_light")),
                        ("dark", t!("ui_theme.mode_dark")),
                    ],
                    move |v| {
                        let mut next = cfg.get_untracked();
                        next.mode = v;
                        commit(next);
                    },
                ),
                None,
            ));
            form = form.child(section_row(
                t!("ui_theme.style"),
                select_field(
                    t!("ui_theme.style"),
                    move || cfg.with(|c| c.style.clone()),
                    vec![
                        ("default", t!("ui_theme.style_default")),
                        ("compact", t!("ui_theme.style_compact")),
                        ("flat", t!("ui_theme.style_flat")),
                    ],
                    move |v| {
                        let mut next = cfg.get_untracked();
                        next.style = v;
                        commit(next);
                    },
                ),
                None,
            ));
            form = form.child(section_row(
                t!("ui_theme.home_status_style"),
                select_field(
                    t!("ui_theme.home_status_style"),
                    move || cfg.with(|c| c.home_status_style.clone()),
                    vec![
                        ("card", t!("ui_theme.home_status_card")),
                        ("classic", t!("ui_theme.home_status_classic")),
                    ],
                    move |v| {
                        let mut next = cfg.get_untracked();
                        next.home_status_style = v;
                        commit(next);
                    },
                ),
                None,
            ));
            form = form.child(slider_row(
                t!("ui_theme.home_status_font_size"),
                move || cfg.with(|c| c.home_status_font_size),
                11.0,
                20.0,
                1.0,
                |size| t!("ui_theme.home_status_font_size_value", size = size).to_string(),
                move |v| {
                    let mut next = cfg.get_untracked();
                    next.home_status_font_size = v;
                    commit(next);
                },
            ));
            form = form.child(section_row(
                t!("ui_theme.scrollbar_mode"),
                select_field(
                    t!("ui_theme.scrollbar_mode"),
                    move || cfg.with(|c| c.scrollbar_mode.clone()),
                    vec![
                        ("scrolling", t!("ui_theme.scrollbar_scrolling")),
                        ("hover", t!("ui_theme.scrollbar_hover")),
                        ("always", t!("ui_theme.scrollbar_always")),
                    ],
                    move |v| {
                        let mut next = cfg.get_untracked();
                        next.scrollbar_mode = v;
                        commit(next);
                    },
                ),
                None,
            ));
            form = form.child(slider_row(
                t!("ui_theme.scrollbar_min_thumb"),
                move || cfg.with(|c| c.scrollbar_min_thumb),
                16.0,
                96.0,
                4.0,
                |v| format!("{v} px"),
                move |v| {
                    let mut next = cfg.get_untracked();
                    next.scrollbar_min_thumb = v;
                    commit(next);
                },
            ));
            accordion()
                .multiple(true)
                .value(expanded)
                .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
                .child(accordion_group(
                    expanded,
                    "style",
                    t!("ui_theme.section_theme"),
                    form,
                ))
                .into_element()
        }
        1 => {
            let mut palette = form_grid();
            for (key, hex) in ACCENTS {
                let selected = cfg.with(|c| c.accent == key);
                palette = palette.child(form_cell(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            ui::button_secondary_state(
                                accent_title(key),
                                move || false,
                                move || {
                                    let mut next = cfg.get_untracked();
                                    next.accent = key.to_string();
                                    commit(next);
                                },
                            )
                            .border_color(move || {
                                if selected {
                                    theme().primary
                                } else {
                                    theme().border
                                }
                            }),
                        )
                        .child(view().w(px(10.0)).h(px(10.0)).rounded_full().bg(move || {
                            if key == "custom" {
                                if dark() {
                                    theme().primary.dark
                                } else {
                                    theme().primary.light
                                }
                            } else {
                                Hsla::parse_hex(hex).unwrap_or_else(|_| {
                                    if dark() {
                                        theme().primary.dark
                                    } else {
                                        theme().primary.light
                                    }
                                })
                            }
                        })),
                ));
            }
            accordion()
                .multiple(true)
                .value(expanded)
                .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
                .child(accordion_group(
                    expanded,
                    "accent",
                    t!("ui_theme.section_accent"),
                    view().w_full().flex_col().gap(px(8.0)).child(palette),
                ))
                .child(accordion_group(
                    expanded,
                    "custom_colors",
                    t!("ui_theme.section_custom_colors"),
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(8.0))
                        .child(color_row(
                            t!("ui_theme.custom_primary"),
                            move || cfg.with(|c| c.custom_primary.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.custom_primary = v;
                                commit(next);
                            },
                        ))
                        .child(color_row(
                            t!("ui_theme.sidebar_color"),
                            move || cfg.with(|c| c.sidebar_color.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.sidebar_color = v;
                                commit(next);
                            },
                        ))
                        .child(color_row(
                            t!("ui_theme.shadow_color"),
                            move || cfg.with(|c| c.shadow_color.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.shadow_color = v;
                                commit(next);
                            },
                        ))
                        .child(
                            text(t!("ui_theme.color_hint"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                ))
                .into_element()
        }
        2 => accordion()
            .multiple(true)
            .value(expanded)
            .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
            .child(accordion_group(
                expanded,
                "layout",
                t!("ui_theme.section_layout"),
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .child(section_row(
                        t!("ui_theme.container_width"),
                        select_field(
                            t!("ui_theme.container_width"),
                            move || cfg.with(|c| c.container_width.clone()),
                            vec![
                                ("full", t!("ui_theme.container_full")),
                                ("fixed", t!("ui_theme.container_fixed")),
                            ],
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.container_width = v;
                                commit(next);
                            },
                        ),
                        None,
                    ))
                    .child(when(
                        move || cfg.with(|c| c.container_width == "fixed"),
                        move || {
                            slider_row(
                                t!("ui_theme.fixed_width"),
                                move || cfg.with(|c| c.fixed_width),
                                960.0,
                                1920.0,
                                20.0,
                                |v| t!("ui_theme.fixed_width_value", width = v).to_string(),
                                move |v| {
                                    let mut next = cfg.get_untracked();
                                    next.fixed_width = v;
                                    commit(next);
                                },
                            )
                        },
                    ))
                    .child(slider_row(
                        t!("ui_theme.sidebar_width"),
                        move || cfg.with(|c| c.sidebar_width),
                        180.0,
                        280.0,
                        4.0,
                        |v| t!("ui_theme.sidebar_width_value", width = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.sidebar_width = v;
                            commit(next);
                        },
                    )),
            ))
            .child(accordion_group(
                expanded,
                "home",
                t!("ui_theme.section_home"),
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .child(section_row(
                        t!("ui_theme.home_status_style"),
                        select_field(
                            t!("ui_theme.home_status_style"),
                            move || cfg.with(|c| c.home_status_style.clone()),
                            vec![
                                ("card", t!("ui_theme.home_status_card")),
                                ("classic", t!("ui_theme.home_status_classic")),
                            ],
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.home_status_style = v;
                                commit(next);
                            },
                        ),
                        None,
                    ))
                    .child(slider_row(
                        t!("ui_theme.home_status_font_size"),
                        move || cfg.with(|c| c.home_status_font_size),
                        11.0,
                        20.0,
                        1.0,
                        |size| t!("ui_theme.home_status_font_size_value", size = size).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.home_status_font_size = v;
                            commit(next);
                        },
                    )),
            ))
            .into_element(),
        3 => accordion()
            .multiple(true)
            .value(expanded)
            .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
            .child(accordion_group(
                expanded,
                "radius",
                t!("ui_theme.section_radius"),
                section_row(
                    t!("ui_theme.radius"),
                    select_field(
                        t!("ui_theme.radius"),
                        move || cfg.with(|c| c.radius.clone()),
                        vec![
                            ("square", t!("ui_theme.radius_square")),
                            ("default", t!("ui_theme.radius_default")),
                            ("small", t!("ui_theme.radius_small")),
                            ("medium", t!("ui_theme.radius_medium")),
                            ("large", t!("ui_theme.radius_large")),
                        ],
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.radius = v;
                            commit(next);
                        },
                    ),
                    None,
                ),
            ))
            .child(accordion_group(
                expanded,
                "opacity",
                t!("ui_theme.section_opacity"),
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .child(slider_row(
                        t!("ui_theme.sidebar_opacity"),
                        move || cfg.with(|c| c.sidebar_opacity),
                        0.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.sidebar_opacity = v;
                            commit(next);
                        },
                    ))
                    .child(slider_row(
                        t!("ui_theme.bg_opacity"),
                        move || cfg.with(|c| c.bg_opacity),
                        0.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.bg_opacity = v;
                            commit(next);
                        },
                    ))
                    .child(slider_row(
                        t!("ui_theme.content_opacity"),
                        move || cfg.with(|c| c.content_opacity),
                        50.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.content_opacity = v;
                            commit(next);
                        },
                    ))
                    .child(slider_row(
                        t!("ui_theme.shadow_opacity"),
                        move || cfg.with(|c| c.shadow_opacity),
                        0.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.shadow_opacity = v;
                            commit(next);
                        },
                    )),
            ))
            .into_element(),
        4 => accordion()
            .multiple(true)
            .value(expanded)
            .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
            .child(accordion_group(
                expanded,
                "panel_assets",
                t!("ui_theme.section_panel_assets"),
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .child(field_group(
                        t!("ui_theme.logo_url"),
                        text_field(
                            String::new(),
                            field_signal(cfg, |c| c.logo_url.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.logo_url = v;
                                commit(next);
                            },
                        ),
                        None,
                    ))
                    .child(field_group(
                        t!("ui_theme.favicon_url"),
                        text_field(
                            String::new(),
                            field_signal(cfg, |c| c.favicon_url.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.favicon_url = v;
                                commit(next);
                            },
                        ),
                        Some(t!("ui_theme.asset_url_hint")),
                    ))
                    .child(field_group(
                        t!("ui_theme.panel_bg_url"),
                        text_field(
                            String::new(),
                            field_signal(cfg, |c| c.panel_bg_url.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.panel_bg_url = v;
                                commit(next);
                            },
                        ),
                        Some(t!("ui_theme.asset_url_hint")),
                    ))
                    .child(slider_row(
                        t!("ui_theme.panel_bg_opacity"),
                        move || cfg.with(|c| c.panel_bg_opacity),
                        0.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.panel_bg_opacity = v;
                            commit(next);
                        },
                    )),
            ))
            .child(accordion_group(
                expanded,
                "login_assets",
                t!("ui_theme.section_login_assets"),
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(8.0))
                    .child(field_group(
                        t!("ui_theme.login_logo_url"),
                        text_field(
                            String::new(),
                            field_signal(cfg, |c| c.login_logo_url.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.login_logo_url = v;
                                commit(next);
                            },
                        ),
                        Some(t!("ui_theme.asset_url_hint")),
                    ))
                    .child(field_group(
                        t!("ui_theme.login_bg_url"),
                        text_field(
                            String::new(),
                            field_signal(cfg, |c| c.login_bg_url.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.login_bg_url = v;
                                commit(next);
                            },
                        ),
                        Some(t!("ui_theme.asset_url_hint")),
                    ))
                    .child(slider_row(
                        t!("ui_theme.login_bg_opacity"),
                        move || cfg.with(|c| c.login_bg_opacity),
                        0.0,
                        100.0,
                        1.0,
                        |v| t!("ui_theme.opacity_value", value = v).to_string(),
                        move |v| {
                            let mut next = cfg.get_untracked();
                            next.login_bg_opacity = v;
                            commit(next);
                        },
                    )),
            ))
            .into_element(),
        _ => {
            let cfg_now = cfg.get();
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(
                    action_group()
                        .child(button_secondary(t!("ui_theme.export"), move || {
                            let json = serde_json::to_string_pretty(&cfg_now).unwrap_or_default();
                            export_text.set(json.clone());
                            let answer = set_clipboard_text(json);
                            spawn(async move {
                                let _ = answer.await;
                            });
                            notice.set(Some((t!("ui_theme.exported").into(), Tone::Success)));
                        }))
                        .child(button_secondary(t!("ui_theme.download"), move || {
                            download_json(&cfg.get_untracked());
                            notice.set(Some((t!("ui_theme.downloaded").into(), Tone::Success)));
                        }))
                        .child(button_danger_outline(
                            t!("ui_theme.reset"),
                            || false,
                            move || reset_open.set(true),
                        )),
                )
                .child(field_group(
                    t!("ui_theme.export"),
                    text_field(String::new(), export_text, move |_| {})
                        .multiline(true)
                        .h(px(110.0)),
                    None,
                ))
                .child(field_group(
                    t!("ui_theme.import"),
                    text_field(
                        t!("ui_theme.import_placeholder").to_string(),
                        import_text,
                        move |_| {},
                    )
                    .multiline(true)
                    .h(px(110.0)),
                    Some(t!("ui_theme.import_hint")),
                ))
                .child(button_primary_state(
                    t!("ui_theme.import"),
                    || false,
                    move || match parse_import(&import_text.get_untracked()) {
                        Ok(next) => {
                            if let Err(error) = save_config(&next) {
                                notice.set(Some((error.into(), Tone::Danger)));
                                return;
                            }
                            let previous = theme_mode.get_untracked();
                            cfg.set(next.clone());
                            apply_config(&next);
                            let mode = ThemeMode::parse(&next.mode);
                            if mode != previous {
                                on_save_theme(mode);
                            }
                            notice.set(Some((t!("ui_theme.imported").into(), Tone::Success)));
                        }
                        Err(error) => notice.set(Some((error.into(), Tone::Danger))),
                    },
                ))
                .into_element()
        }
    });

    let reset_dialog = dynamic(move || {
        if !reset_open.get() {
            return None;
        }
        let close = move || reset_open.set(false);
        let body = view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(8.0))
            .child(inline_alert(t!("ui_theme.reset_body"), || Tone::Warning));
        let footer = action_group()
            .child(button_secondary_state(t!("common.cancel"), || false, close))
            .child(button_danger_outline(
                t!("ui_theme.reset"),
                || false,
                move || {
                    let defaults = ThemeConfig::default();
                    let _ = save_config(&defaults);
                    let previous = theme_mode.get_untracked();
                    cfg.set(defaults.clone());
                    apply_config(&defaults);
                    if previous != ThemeMode::System {
                        on_save_theme(ThemeMode::System);
                    }
                    reset_open.set(false);
                    notice.set(Some((t!("ui_theme.reset_ok").into(), Tone::Success)));
                },
            ));
        Some(modal_frame(
            ModalFrame::new(t!("ui_theme.reset_title"), 440.0, Rc::new(close), body)
                .badge(t!("chrome2_command_danger"), Tone::Danger)
                .footer(footer),
        ))
    });

    let tabs_list = {
        let mut row = tabs()
            .orientation(Some(nsh_core::geometry::Axis::Horizontal))
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(6.0))
            .accessibility_label(t!("settings.appearance_title"));
        for (idx, key) in [
            "ui_theme.tab_style",
            "ui_theme.tab_color",
            "ui_theme.tab_layout",
            "ui_theme.tab_radius",
            "ui_theme.tab_assets",
            "ui_theme.tab_config",
        ]
        .iter()
        .enumerate()
        {
            let key = *key;
            row = row.child(tab_button(
                t!(key),
                move || tab.get() == idx,
                move || tab.set(idx),
            ));
        }
        row
    };

    card()
        .w_full()
        .child(
            text(t!("settings.appearance_title"))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(t!("settings.appearance_desc"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(tabs_list)
        .child(content)
        .child(crate::interaction::shortcut_settings())
        .child(when(
            move || saving.get(),
            move || status_badge(t!("settings.saving"), || Tone::Info),
        ))
        .child(when(
            move || !saving.get() && !save_msg.get().is_empty(),
            move || {
                inline_alert(
                    move || save_msg.get(),
                    move || {
                        if save_is_error.get() {
                            Tone::Danger
                        } else {
                            Tone::Success
                        }
                    },
                )
            },
        ))
        .child(reset_dialog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_applies_default_token() {
        crate::with_page_owner(|| {
            let cfg = ThemeConfig::default();
            assert!(validate(&cfg).is_ok());
            assert_eq!(primary_of(&cfg), "#20a53a");
            let json = theme_tokens_json(&cfg);
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["cssVars"]["theme"]["radius"], "0.625rem");
            assert_eq!(value["cssVars"]["light"]["primary"], "#20a53a");
        });
    }

    #[test]
    fn import_rejects_bad_schema_and_bad_fields() {
        crate::with_page_owner(|| {
            assert!(parse_import(r#"{"schema":99}"#).is_err());
            assert!(parse_import("not json").is_err());
            let mut bad = ThemeConfig::default();
            bad.radius = "huge".into();
            assert!(parse_import(&serde_json::to_string(&bad).unwrap()).is_err());
            let mut ok = ThemeConfig::default();
            ok.accent = "violet".into();
            ok.radius = "large".into();
            let parsed = parse_import(&serde_json::to_string(&ok).unwrap()).unwrap();
            assert_eq!(parsed.accent, "violet");
            assert_eq!(primary_of(&parsed), "#7c3aed");
        });
    }
}
