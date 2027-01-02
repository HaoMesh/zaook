//! 界面主题系统（P2-10）：主题风格、主题色、布局、圆角与透明度、图标背景、配置导入导出。
//!
//! 配置通过 NSH Storage 持久化；`interaction::configure_scrollbars()` 在应用启动时
//! 读取同一份配置并即时应用到滚动条与主题 Token。

use std::{cell::RefCell, rc::Rc};

use nsh_base::{
    ColorPickerEvent, SliderValue, accordion, accordion_header, accordion_item, accordion_panel,
    accordion_trigger, button, color_field, color_picker, slider, tab, tabs, theme,
};
use nsh_core::{prelude::*, storage::Storage, t};
use serde::{Deserialize, Serialize};

use crate::{
    ThemeMode,
    command_ui::bridge_message_tone,
    icons::{Icon, ui_icon},
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary,
        button_secondary_state, card, field_group, inline_alert, modal_frame, status_badge,
        text_field,
    },
    ui_layout::{self, action_group, form_cell, form_grid},
};

const THEME_KEY: &str = "zaook.ui.theme_config";
const SCHEMA: u32 = 1;
const FONT_MONO: &str = "Consolas, 'Cascadia Mono', 'JetBrains Mono', 'SFMono-Regular', Menlo, Monaco, 'Liberation Mono', 'Courier New', monospace";
const DEFAULT_SIDEBAR_COLOR: &str = "#fafafa";
/// 旧版单色主色键：仅用于读取旧配置时迁移为跟随当前主题预设。
const LEGACY_ACCENT_KEYS: [&str; 7] = [
    "baota-green",
    "forest-green",
    "emerald-green",
    "violet",
    "sky-blue",
    "sakura-pink",
    "dark-gold",
];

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
    #[serde(default = "default_preset")]
    pub preset: String,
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
    "preset".into()
}
fn default_preset() -> String {
    DEFAULT_THEME_PRESET.into()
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
    DEFAULT_SIDEBAR_COLOR.into()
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
            preset: default_preset(),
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

pub const DEFAULT_THEME_PRESET: &str = "primer";

/// 全部主题共享的 39 个 cssVars Token 键（顺序与各预设 `light_tokens` / `dark_tokens` 一致）。
pub const TOKEN_KEYS: [&str; 39] = [
    "background",
    "foreground",
    "card",
    "card-foreground",
    "popover",
    "popover-foreground",
    "primary",
    "primary-foreground",
    "secondary",
    "secondary-foreground",
    "muted",
    "muted-foreground",
    "accent",
    "accent-foreground",
    "destructive",
    "border",
    "input",
    "ring",
    "sidebar",
    "sidebar-foreground",
    "sidebar-primary",
    "sidebar-primary-foreground",
    "sidebar-accent",
    "sidebar-accent-foreground",
    "sidebar-border",
    "sidebar-ring",
    "success",
    "success-foreground",
    "warning",
    "warning-foreground",
    "folder",
    "file",
    "file-text",
    "file-code",
    "file-image",
    "file-archive",
    "file-video",
    "file-audio",
    "file-pdf",
];

/// 主题预设：一套 Light/Dark 完整 Token 映射与预览色板。
#[derive(Clone, Copy, Debug)]
pub struct ThemePreset {
    pub id: &'static str,
    pub name: &'static str,
    pub tag: &'static str,
    pub light_preview: [&'static str; 4],
    pub dark_preview: [&'static str; 4],
    pub light_tokens: [&'static str; 39],
    pub dark_tokens: [&'static str; 39],
}

impl ThemePreset {
    /// 按 Token 键读取当前预设 Light/Dark 的精确色值。
    pub fn token(&self, dark: bool, key: &str) -> Option<&'static str> {
        let index = TOKEN_KEYS.iter().position(|name| *name == key)?;
        Some(if dark {
            self.dark_tokens[index]
        } else {
            self.light_tokens[index]
        })
    }

    /// 按 Token 键顺序迭代当前预设 Light/Dark 的完整映射。
    pub fn tokens(&self, dark: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
        let values = if dark {
            &self.dark_tokens
        } else {
            &self.light_tokens
        };
        TOKEN_KEYS.into_iter().zip(values.iter().copied())
    }
}

pub const THEME_PRESETS: &[ThemePreset] = &[
    ThemePreset {
        id: "primer",
        name: "GitHub Primer",
        tag: "默认 · 中性标准",
        light_preview: ["#f6f8fa", "#ffffff", "#0969da", "#d1d9e0"],
        dark_preview: ["#0d1117", "#151b23", "#4493f8", "#30363d"],
        light_tokens: [
            "#f6f8fa", "#1f2328", "#ffffff", "#1f2328", "#ffffff", "#1f2328", "#0969da", "#ffffff",
            "#eef1f4", "#1f2328", "#eef1f4", "#59636e", "#eaf3ff", "#0550ae", "#cf222e", "#d1d9e0",
            "#bfc8d2", "#54aeff", "#ffffff", "#32383f", "#0969da", "#ffffff", "#edf4ff", "#0550ae",
            "#d1d9e0", "#54aeff", "#1a7f37", "#ffffff", "#9a6700", "#ffffff", "#c68a1a", "#59636e",
            "#0969da", "#8250df", "#1a7f37", "#bc4c00", "#bf3989", "#0b7a8c", "#cf222e",
        ],
        dark_tokens: [
            "#0d1117", "#e6edf3", "#151b23", "#e6edf3", "#1c2128", "#e6edf3", "#4493f8", "#0a1019",
            "#21262d", "#e6edf3", "#21262d", "#8d96a0", "#162439", "#79c0ff", "#f85149", "#30363d",
            "#3d444d", "#4493f8", "#10151d", "#c9d1d9", "#4493f8", "#0a1019", "#162439", "#79c0ff",
            "#262c36", "#4493f8", "#3fb950", "#041f0b", "#d29922", "#1f1402", "#e3b341", "#8d96a0",
            "#58a6ff", "#bc8cff", "#3fb950", "#f0883e", "#f778ba", "#39c5cf", "#f85149",
        ],
    },
    ThemePreset {
        id: "nord",
        name: "Nord",
        tag: "极地冷灰",
        light_preview: ["#eceff4", "#f8fafc", "#4c6e94", "#d8dee9"],
        dark_preview: ["#2e3440", "#353c4a", "#88c0d0", "#434c5e"],
        light_tokens: [
            "#eceff4", "#2e3440", "#f8fafc", "#2e3440", "#ffffff", "#2e3440", "#4c6e94", "#ffffff",
            "#e5e9f0", "#2e3440", "#e5e9f0", "#4c566a", "#dfe7f0", "#37567a", "#b44c56", "#d8dee9",
            "#c4cddb", "#81a1c1", "#f4f6fa", "#3b4252", "#4c6e94", "#ffffff", "#e1e8f2", "#37567a",
            "#d8dee9", "#81a1c1", "#4d7c4a", "#ffffff", "#9a6b25", "#ffffff", "#b5853b", "#5d687d",
            "#4c6e94", "#8a6584", "#4d7c4a", "#b0654a", "#99607b", "#477e87", "#b44c56",
        ],
        dark_tokens: [
            "#2e3440", "#eceff4", "#353c4a", "#eceff4", "#3b4252", "#eceff4", "#88c0d0", "#1f242d",
            "#3b4252", "#eceff4", "#3b4252", "#9aa5b8", "#374557", "#88c0d0", "#df7f88", "#434c5e",
            "#4c566a", "#88c0d0", "#292e39", "#d8dee9", "#88c0d0", "#1f242d", "#354354", "#88c0d0",
            "#3b4252", "#88c0d0", "#a3be8c", "#1f291c", "#ebcb8b", "#2e2410", "#ebcb8b", "#9aa5b8",
            "#81a1c1", "#b48ead", "#a3be8c", "#d08770", "#c492aa", "#88c0d0", "#df7f88",
        ],
    },
    ThemePreset {
        id: "flexoki",
        name: "Flexoki",
        tag: "纸墨高对比",
        light_preview: ["#f2f0e5", "#fffcf0", "#205ea6", "#dad8ce"],
        dark_preview: ["#100f0f", "#1c1b1a", "#4385be", "#343331"],
        light_tokens: [
            "#f2f0e5", "#100f0f", "#fffcf0", "#100f0f", "#fffcf0", "#100f0f", "#205ea6", "#fffcf0",
            "#e6e4d9", "#100f0f", "#e6e4d9", "#5e5d59", "#e5edf2", "#1c4f8a", "#af3029", "#dad8ce",
            "#cecdc3", "#4385be", "#faf7eb", "#282726", "#205ea6", "#fffcf0", "#e8eef0", "#205ea6",
            "#dad8ce", "#4385be", "#5c750a", "#fffcf0", "#a07600", "#fffcf0", "#ad8301", "#6f6e69",
            "#205ea6", "#5e409d", "#66800b", "#bc5215", "#a02f6f", "#24837b", "#af3029",
        ],
        dark_tokens: [
            "#100f0f", "#cecdc3", "#1c1b1a", "#cecdc3", "#242321", "#cecdc3", "#4385be", "#100f0f",
            "#282726", "#cecdc3", "#282726", "#878580", "#1b2936", "#89bce6", "#d14d41", "#343331",
            "#403e3c", "#4385be", "#161514", "#b7b5ac", "#4385be", "#100f0f", "#1c2a37", "#7bb3e0",
            "#2d2c2a", "#4385be", "#879a39", "#141908", "#d0a215", "#1f1703", "#d0a215", "#878580",
            "#4385be", "#8b7ec8", "#879a39", "#da702c", "#ce5d97", "#3aa99f", "#d14d41",
        ],
    },
    ThemePreset {
        id: "catppuccin",
        name: "Catppuccin",
        tag: "现代柔和",
        light_preview: ["#eff1f5", "#fbfcfe", "#1e66f5", "#ccd0da"],
        dark_preview: ["#181825", "#1e1e2e", "#89b4fa", "#313244"],
        light_tokens: [
            "#eff1f5", "#4c4f69", "#fbfcfe", "#4c4f69", "#ffffff", "#4c4f69", "#1e66f5", "#ffffff",
            "#e6e9ef", "#4c4f69", "#e6e9ef", "#5c5f77", "#dfe8fc", "#1752c8", "#d20f39", "#ccd0da",
            "#bcc0cc", "#7287fd", "#e6e9ef", "#4c4f69", "#1e66f5", "#ffffff", "#dce5fb", "#1752c8",
            "#ccd0da", "#7287fd", "#2d8627", "#ffffff", "#a8680a", "#ffffff", "#c87f14", "#6c6f85",
            "#1e66f5", "#8839ef", "#40a02b", "#fe640b", "#ea76cb", "#179299", "#d20f39",
        ],
        dark_tokens: [
            "#181825", "#cdd6f4", "#1e1e2e", "#cdd6f4", "#262638", "#cdd6f4", "#89b4fa", "#11111b",
            "#2a2b3d", "#cdd6f4", "#2a2b3d", "#a6adc8", "#25314d", "#b4d0fb", "#f38ba8", "#313244",
            "#45475a", "#89b4fa", "#141420", "#bac2de", "#89b4fa", "#11111b", "#232e47", "#89b4fa",
            "#2b2c3d", "#89b4fa", "#a6e3a1", "#111f14", "#f9e2af", "#241c0a", "#f9e2af", "#a6adc8",
            "#89b4fa", "#cba6f7", "#a6e3a1", "#fab387", "#f5c2e7", "#94e2d5", "#f38ba8",
        ],
    },
    ThemePreset {
        id: "everforest",
        name: "Everforest",
        tag: "苔藓护眼",
        light_preview: ["#efebd4", "#fdf6e3", "#357a5c", "#d8d3ba"],
        dark_preview: ["#272e33", "#2d353b", "#a7c080", "#414b50"],
        light_tokens: [
            "#efebd4", "#3f4a50", "#fdf6e3", "#3f4a50", "#fffbef", "#3f4a50", "#357a5c", "#fdf6e3",
            "#e6e2cc", "#3f4a50", "#e6e2cc", "#637073", "#e2ece4", "#2a634a", "#c94c4e", "#d8d3ba",
            "#c5c0a8", "#6aa888", "#f4f0d9", "#4a575e", "#357a5c", "#fdf6e3", "#e3ede4", "#2a634a",
            "#dcd7be", "#6aa888", "#5c7a12", "#fdf6e3", "#9e6c0d", "#fdf6e3", "#b8841c", "#708089",
            "#3a84b0", "#b55d87", "#6f8714", "#cc6b2c", "#a85b7c", "#358f74", "#c94c4e",
        ],
        dark_tokens: [
            "#272e33", "#d3c6aa", "#2d353b", "#d3c6aa", "#343f44", "#d3c6aa", "#a7c080", "#1e2428",
            "#374145", "#d3c6aa", "#374145", "#9da9a0", "#38453c", "#b9d194", "#e67e80", "#414b50",
            "#4f585e", "#a7c080", "#232a2e", "#bec5b2", "#a7c080", "#1e2428", "#344239", "#a7c080",
            "#3a4449", "#a7c080", "#83c092", "#1a261e", "#dbbc7f", "#292111", "#dbbc7f", "#9da9a0",
            "#7fbbb3", "#d699b6", "#a7c080", "#e69875", "#d699b6", "#83c092", "#e67e80",
        ],
    },
    ThemePreset {
        id: "gruvbox",
        name: "Gruvbox",
        tag: "复古暖炭",
        light_preview: ["#f2e5bc", "#fbf1c7", "#076678", "#d5c4a1"],
        dark_preview: ["#1d2021", "#282828", "#83a598", "#3c3836"],
        light_tokens: [
            "#f2e5bc", "#3c3836", "#fbf1c7", "#3c3836", "#fdf6d9", "#3c3836", "#076678", "#fbf1c7",
            "#ebdbb2", "#3c3836", "#ebdbb2", "#665c54", "#e2e7dc", "#075766", "#b8251e", "#d5c4a1",
            "#bdae93", "#458588", "#f6eccb", "#504945", "#076678", "#fbf1c7", "#e3e8dc", "#075766",
            "#d5c4a1", "#458588", "#636b0a", "#fbf1c7", "#9e6705", "#fbf1c7", "#b57614", "#7c6f64",
            "#076678", "#8f3f71", "#79740e", "#af3a03", "#9d4b7c", "#427b58", "#b8251e",
        ],
        dark_tokens: [
            "#1d2021", "#ebdbb2", "#282828", "#ebdbb2", "#32302f", "#ebdbb2", "#83a598", "#1d2021",
            "#32302f", "#ebdbb2", "#32302f", "#a89984", "#2e3b38", "#a9c5b9", "#ea6962", "#3c3836",
            "#504945", "#83a598", "#222323", "#d5c4a1", "#83a598", "#1d2021", "#2d3a37", "#83a598",
            "#3c3836", "#83a598", "#a9b665", "#1d2014", "#d8a657", "#241b0c", "#d8a657", "#a89984",
            "#7daea3", "#d3869b", "#a9b665", "#e78a4e", "#d3869b", "#89b482", "#ea6962",
        ],
    },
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

/// alpha 为 100 时保留原始 Hex，避免默认态被 rgba 近似色替换。
fn with_alpha(hex: &str, alpha: u32) -> String {
    if alpha >= 100 {
        hex.to_string()
    } else {
        rgba(hex, alpha)
    }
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

pub(crate) fn preset_of(cfg: &ThemeConfig) -> &'static ThemePreset {
    THEME_PRESETS
        .iter()
        .find(|preset| preset.id == cfg.preset)
        .unwrap_or(&THEME_PRESETS[0])
}

fn primary_of(cfg: &ThemeConfig) -> String {
    if cfg.accent == "custom" {
        cfg.custom_primary.clone()
    } else {
        preset_of(cfg)
            .token(false, "primary")
            .unwrap_or("#0969da")
            .to_string()
    }
}

/// 旧版单色主色键迁移为跟随当前主题预设的主色。
fn normalize_config(mut cfg: ThemeConfig) -> ThemeConfig {
    if LEGACY_ACCENT_KEYS.contains(&cfg.accent.as_str()) {
        cfg.accent = default_accent();
    }
    cfg
}

/// 在主题预设 Token 上叠加用户自定义项（透明度、自定义主色、侧栏色）。
fn resolve_token(
    cfg: &ThemeConfig,
    key: &str,
    base: &str,
    custom_primary: Option<&str>,
    custom_primary_fg: Option<&str>,
) -> String {
    if let Some(primary) = custom_primary {
        match key {
            "primary" | "ring" | "sidebar-primary" | "sidebar-ring" => return primary.to_string(),
            "primary-foreground" | "sidebar-primary-foreground" => {
                return custom_primary_fg.unwrap_or("#ffffff").to_string();
            }
            _ => {}
        }
    }
    match key {
        "background" => with_alpha(base, cfg.bg_opacity),
        "card" => with_alpha(base, cfg.content_opacity),
        "sidebar" => {
            if cfg
                .sidebar_color
                .eq_ignore_ascii_case(DEFAULT_SIDEBAR_COLOR)
            {
                with_alpha(base, cfg.sidebar_opacity)
            } else {
                with_alpha(&cfg.sidebar_color, cfg.sidebar_opacity)
            }
        }
        _ => base.to_string(),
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
        "preset",
        &cfg.preset,
        &THEME_PRESETS.iter().map(|p| p.id).collect::<Vec<_>>(),
    )?;
    check_choice("accent", &cfg.accent, &["preset", "custom"])?;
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
        .map(normalize_config)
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
    let cfg = normalize_config(cfg);
    validate(&cfg)?;
    Ok(cfg)
}

/// 由配置生成 NSH 主题 Token JSON（shadcn cssVars 格式，含 39 个 Token 的完整 Light/Dark 映射）。
pub(crate) fn theme_tokens_json(cfg: &ThemeConfig) -> String {
    let preset = preset_of(cfg);
    let radius = RADII
        .iter()
        .find(|(k, _)| *k == cfg.radius)
        .map(|(_, v)| *v)
        .unwrap_or("0.625rem");
    let radius = if cfg.style == "flat" { "0rem" } else { radius };
    let shadow = with_alpha(&cfg.shadow_color, cfg.shadow_opacity);
    let custom_primary_owned = (cfg.accent == "custom").then(|| primary_of(cfg));
    let custom_primary = custom_primary_owned.as_deref();
    let custom_primary_fg = custom_primary.map(foreground_for);
    let mut light = serde_json::Map::new();
    let mut dark = serde_json::Map::new();
    for ((key, light_base), (_, dark_base)) in preset.tokens(false).zip(preset.tokens(true)) {
        let light_value = resolve_token(cfg, key, light_base, custom_primary, custom_primary_fg);
        let dark_value = resolve_token(cfg, key, dark_base, custom_primary, custom_primary_fg);
        light.insert(key.to_string(), serde_json::Value::String(light_value));
        dark.insert(key.to_string(), serde_json::Value::String(dark_value));
    }
    light.insert(
        "zaook-shadow".into(),
        serde_json::Value::String(shadow.clone()),
    );
    dark.insert("zaook-shadow".into(), serde_json::Value::String(shadow));
    serde_json::json!({
        "cssVars": {
            "theme": { "radius": radius, "font-mono": FONT_MONO },
            "light": light,
            "dark": dark,
        }
    })
    .to_string()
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

fn preset_title(preset: &ThemePreset) -> String {
    match preset.id {
        "primer" => t!("ui_theme.preset_primer"),
        "nord" => t!("ui_theme.preset_nord"),
        "flexoki" => t!("ui_theme.preset_flexoki"),
        "catppuccin" => t!("ui_theme.preset_catppuccin"),
        "everforest" => t!("ui_theme.preset_everforest"),
        "gruvbox" => t!("ui_theme.preset_gruvbox"),
        _ => preset.name.to_string(),
    }
}

fn preset_tag(preset: &ThemePreset) -> String {
    match preset.id {
        "primer" => t!("ui_theme.preset_primer_tag"),
        "nord" => t!("ui_theme.preset_nord_tag"),
        "flexoki" => t!("ui_theme.preset_flexoki_tag"),
        "catppuccin" => t!("ui_theme.preset_catppuccin_tag"),
        "everforest" => t!("ui_theme.preset_everforest_tag"),
        "gruvbox" => t!("ui_theme.preset_gruvbox_tag"),
        _ => preset.tag.to_string(),
    }
}

fn preset_swatch(light_hex: &'static str, dark_hex: &'static str) -> View {
    view()
        .flex_1()
        .h(px(14.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(move || theme().border.opacity(0.6))
        .bg(move || {
            let hex = if dark() { dark_hex } else { light_hex };
            Hsla::parse_hex(hex).unwrap_or_else(|_| {
                if dark() {
                    theme().border.dark
                } else {
                    theme().border.light
                }
            })
        })
}

fn preset_card(
    preset: &'static ThemePreset,
    selected: bool,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let name = preset_title(preset);
    let tag = preset_tag(preset);
    let accessibility_name = name.clone();
    let mut swatches = view().w_full().flex_row().items_center().gap(px(4.0));
    for index in 0..4 {
        swatches = swatches.child(preset_swatch(
            preset.light_preview[index],
            preset.dark_preview[index],
        ));
    }
    button()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .items_start()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(move || theme().background)
        .border_1()
        .border_color(move || {
            if selected {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(move |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .accessibility_label(accessibility_name)
        .on_press(on_press)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    text(name)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    ui_icon(Icon::Check, 14.0)
                        .text_color(move || theme().primary)
                        .opacity(if selected { 1.0 } else { 0.0 }),
                ),
        )
        .child(
            text(tag)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .child(swatches)
        .into_element()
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
        SharedString::from("preset"),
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
            let mut presets = form_grid();
            for preset in THEME_PRESETS {
                let selected = cfg.with(|c| c.preset == preset.id);
                presets = presets.child(form_cell(preset_card(preset, selected, move || {
                    let mut next = cfg.get_untracked();
                    if next.preset != preset.id {
                        next.preset = preset.id.to_string();
                        commit(next);
                    }
                })));
            }
            let custom_primary_active = cfg.with(|c| c.accent == "custom");
            accordion()
                .multiple(true)
                .value(expanded)
                .on_change(move |next: &Vec<SharedString>| expanded.set(next.clone()))
                .child(accordion_group(
                    expanded,
                    "preset",
                    t!("ui_theme.section_preset"),
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(8.0))
                        .child(presets)
                        .child(
                            text(t!("ui_theme.preset_hint"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                ))
                .child(accordion_group(
                    expanded,
                    "custom_primary",
                    t!("ui_theme.section_custom_primary"),
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(
                                    button_secondary_state(
                                        t!("ui_theme.custom_primary_follow"),
                                        move || false,
                                        move || {
                                            let mut next = cfg.get_untracked();
                                            if next.accent != "preset" {
                                                next.accent = default_accent();
                                                commit(next);
                                            }
                                        },
                                    )
                                    .border_color(move || {
                                        if custom_primary_active {
                                            theme().border
                                        } else {
                                            theme().primary
                                        }
                                    }),
                                )
                                .child(
                                    button_secondary_state(
                                        t!("ui_theme.custom_primary_use"),
                                        move || false,
                                        move || {
                                            let mut next = cfg.get_untracked();
                                            if next.accent != "custom" {
                                                next.accent = "custom".into();
                                                commit(next);
                                            }
                                        },
                                    )
                                    .border_color(move || {
                                        if custom_primary_active {
                                            theme().primary
                                        } else {
                                            theme().border
                                        }
                                    }),
                                ),
                        )
                        .child(color_row(
                            t!("ui_theme.custom_primary"),
                            move || cfg.with(|c| c.custom_primary.clone()),
                            move |v| {
                                let mut next = cfg.get_untracked();
                                next.custom_primary = v;
                                next.accent = "custom".into();
                                commit(next);
                            },
                        ))
                        .child(
                            text(t!("ui_theme.custom_primary_hint"))
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        ),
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
            assert_eq!(cfg.preset, "primer");
            assert_eq!(primary_of(&cfg), "#0969da");
            let json = theme_tokens_json(&cfg);
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["cssVars"]["theme"]["radius"], "0.625rem");
            assert_eq!(value["cssVars"]["light"]["primary"], "#0969da");
            assert_eq!(value["cssVars"]["dark"]["background"], "#0d1117");
            assert_eq!(value["cssVars"]["light"].as_object().unwrap().len(), 40);
            assert_eq!(value["cssVars"]["dark"].as_object().unwrap().len(), 40);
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
            ok.preset = "nord".into();
            ok.radius = "large".into();
            let parsed = parse_import(&serde_json::to_string(&ok).unwrap()).unwrap();
            assert_eq!(parsed.preset, "nord");
            assert_eq!(primary_of(&parsed), "#4c6e94");
            let mut custom = ThemeConfig::default();
            custom.accent = "custom".into();
            custom.custom_primary = "#7c3aed".into();
            let parsed = parse_import(&serde_json::to_string(&custom).unwrap()).unwrap();
            assert_eq!(primary_of(&parsed), "#7c3aed");
        });
    }
}
