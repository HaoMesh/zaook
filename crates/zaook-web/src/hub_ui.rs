//! Shared hub DTOs and small display helpers used by Bot, Connector,
//! Approval, Connection and Health pages.
use nsh_base::theme;
use nsh_core::prelude::*;
use serde::Deserialize;

use crate::{pages::format_datetime_utc8, ui::Tone, ui_layout::BODY_SIZE};

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Param {
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Tool {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub connector: String,
    #[serde(default)]
    pub classification: String,
    #[serde(default)]
    pub approval: String,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub parameters: Vec<Param>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Connector {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub tools: Vec<Tool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Skill {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_tools: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct ConnectionChoice {
    pub id: i64,
    pub name: String,
    pub kind: String,
}

pub(crate) fn permitted(permission: &str) -> bool {
    crate::auth_signals().is_none_or(|auth| {
        auth.permissions
            .with(|list| list.iter().any(|p| p == "*" || p == permission))
    })
}

pub(crate) fn visible(slug: &str) -> bool {
    match slug {
        "events" | "bots" | "connectors" | "approvals" => permitted("bots.read"),
        "channels" | "connections" => permitted("connections.read"),
        "resources" | "health-center" => permitted("system.read"),
        _ => true,
    }
}

pub(crate) fn is_write(tool: &Tool) -> bool {
    matches!(tool.classification.as_str(), "write" | "sensitive_write")
}

pub(crate) fn classification_label(class: &str) -> &'static str {
    match class {
        "read" => "只读",
        "write" => "写入",
        "sensitive_write" => "敏感写入",
        _ => "工具",
    }
}

pub(crate) fn classification_tone(class: &str) -> Tone {
    match class {
        "read" => Tone::Success,
        "write" => Tone::Warning,
        "sensitive_write" => Tone::Danger,
        _ => Tone::Muted,
    }
}

pub(crate) fn classification_view(class: &str) -> (&'static str, Tone) {
    match class {
        "read" => ("只读", Tone::Success),
        "write" => ("写入", Tone::Warning),
        "sensitive_write" => ("敏感写入", Tone::Danger),
        _ => ("未知风险", Tone::Muted),
    }
}

pub(crate) fn run_status(status: &str) -> (&'static str, Tone) {
    match status {
        "queued" => ("排队中", Tone::Muted),
        "running" => ("运行中", Tone::Info),
        "waiting_approval" => ("待授权", Tone::Warning),
        "succeeded" => ("已完成", Tone::Success),
        "failed" => ("失败", Tone::Danger),
        "cancelled" => ("已取消", Tone::Muted),
        "needs_attention" => ("需关注", Tone::Warning),
        _ => ("未知状态", Tone::Muted),
    }
}

pub(crate) fn approval_status(status: &str) -> (&'static str, Tone) {
    match status {
        "pending" => ("待处理", Tone::Warning),
        "approved" => ("已批准", Tone::Success),
        "denied" => ("已拒绝", Tone::Danger),
        "expired" => ("已过期", Tone::Muted),
        _ => ("未知状态", Tone::Muted),
    }
}

pub(crate) fn stamp(ts: i64) -> String {
    if ts <= 0 {
        return "时间未知".into();
    }
    format_datetime_utc8(ts.saturating_mul(1000) as u64)
}

pub(crate) fn clip(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

/// Render long or untrusted text as wrapped fixed-width body lines.
pub(crate) fn pre_text(value: String) -> View {
    let lines: Vec<View> = value
        .lines()
        .map(|line| {
            let line = if line.is_empty() {
                " ".to_string()
            } else {
                line.to_string()
            };
            view().w_full().min_w(px(0.0)).child(
                text(line)
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(BODY_SIZE))
                    .text_color(move || theme().foreground),
            )
        })
        .collect();
    view().w_full().min_w(px(0.0)).flex_col().children(lines)
}

pub(crate) fn paragraph(value: impl IntoReactive<SharedString> + 'static) -> View {
    view().w_full().min_w(px(0.0)).child(
        text(value)
            .w_full()
            .min_w(px(0.0))
            .text_size(px(BODY_SIZE))
            .text_color(move || theme().foreground),
    )
}

pub(crate) fn muted_text(value: impl IntoReactive<SharedString> + 'static) -> View {
    view().w_full().min_w(px(0.0)).child(
        text(value)
            .w_full()
            .min_w(px(0.0))
            .text_size(px(BODY_SIZE))
            .text_color(move || theme().muted_foreground),
    )
}
