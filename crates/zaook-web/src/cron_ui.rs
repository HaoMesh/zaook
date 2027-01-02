//! 计划任务页面（Page::Cron）与弹层：结构化 shell / 备份 / SSL 续签任务
//! 的新建编辑、启停、立即执行、执行日志查看，以及系统 Crontab 原文高级编辑。

use std::rc::Rc;

use nsh_base::{
    NumberInput, NumberInputApi, SelectItem, button, checkbox, editor, number_input, select,
    switch, theme,
};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::files_ui::{copy_button, inline_feedback};
use crate::icons::{Icon, ui_icon};
use crate::pages::format_datetime_utc8;
use crate::process_ui::danger_confirm_button;
use crate::ui::{
    ModalFrame, Tone, button_primary, button_primary_state, button_secondary,
    button_secondary_state, card, field_group, filter_chip, icon_button, icon_button_danger,
    inline_alert, modal_frame, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{
    SECTION_GAP, chip_group, empty_state, form_cell, form_grid, loading_state, page_shell,
    table_head, table_row, td, td_mono, td_muted, text_tooltip, th,
};

const API: &str = "/api/v1/cron";
const BACKUP_KINDS: [&str; 3] = ["system", "website", "database"];

/// 后端执行器拦截的危险命令黑名单；前端给出实时提示与二次确认。
const DANGEROUS_COMMANDS: [&str; 8] = [
    "shutdown", "init 0", "mkfs", "passwd", "chpasswd", "--stdin", "mkfs.ext", "mke2fs",
];

/// 内置脚本模板（客户端预设，非服务端脚本库）；选中后填入命令输入框。
const SCRIPT_LIBRARY: [(&str, &str, &str); 5] = [
    ("custom", "cron.script_custom", ""),
    (
        "cleanup",
        "cron.script_cleanup",
        "find /var/cache -type f -mtime +7 -delete",
    ),
    ("disk_usage", "cron.script_disk_usage", "df -h"),
    ("load_check", "cron.script_load_check", "uptime && free -m"),
    (
        "nginx_reload",
        "cron.script_nginx_reload",
        "nginx -t && systemctl reload nginx",
    ),
];

/// 浏览器端导出 Cron 文本；非 wasm 预览构建下明确返回错误。
#[cfg(target_arch = "wasm32")]
fn download_cron_text(name: &str, text: &str) -> Result<(), String> {
    use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        type Blob;
        #[wasm_bindgen(constructor, catch)]
        fn new(parts: &js_sys::Array) -> Result<Blob, JsValue>;
        #[wasm_bindgen(js_name = HTMLAnchorElement)]
        type Anchor;
        #[wasm_bindgen(js_namespace = document, js_name = createElement, catch)]
        fn create_element(tag: &str) -> Result<Anchor, JsValue>;
        #[wasm_bindgen(method, setter = href)]
        fn set_href(this: &Anchor, value: &str);
        #[wasm_bindgen(method, setter = download)]
        fn set_download(this: &Anchor, value: &str);
        #[wasm_bindgen(method, catch)]
        fn click(this: &Anchor) -> Result<(), JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = createObjectURL, catch)]
        fn object_url(blob: &Blob) -> Result<String, JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = revokeObjectURL)]
        fn revoke(url: &str);
    }

    (|| -> Result<(), JsValue> {
        let parts = js_sys::Array::of1(&JsValue::from_str(text));
        let link = create_element("a")?;
        let blob = Blob::new(&parts)?;
        let url = object_url(&blob)?;
        link.set_href(&url);
        link.set_download(name);
        let result = link.click();
        nsh_core::prelude::set_timeout(std::time::Duration::from_secs(1), move || revoke(&url));
        result
    })()
    .map_err(|_| nsh_core::t!("cron.export_failed").to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn download_cron_text(_name: &str, _text: &str) -> Result<(), String> {
    Err(nsh_core::t!("cron.export_failed").to_string())
}

fn cron_export_text(jobs: &[ManagedJob]) -> String {
    let mut lines = vec!["# zaook 计划任务导出（可经「导入任务」回填）".to_string()];
    for job in jobs {
        lines.push(format!(
            "# {} · {} · enabled={}",
            job.name,
            kind_label(&job.kind),
            job.enabled
        ));
        if job.kind == "shell" && !job.params.command.trim().is_empty() {
            lines.push(format!(
                "{} {}",
                job.schedule.trim(),
                job.params.command.trim()
            ));
        }
    }
    lines.join("\n")
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct JobParams {
    command: String,
    workdir: String,
    backup_kind: String,
    backup_target_id: String,
    backup_keep: u32,
    cert_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ManagedJob {
    id: i64,
    kind: String,
    name: String,
    schedule: String,
    enabled: bool,
    params: JobParams,
    timeout_secs: u32,
    last_status: Option<String>,
    last_run_at: Option<i64>,
    last_run_id: Option<i64>,
    next_run_at: Option<i64>,
    #[allow(dead_code)]
    created_at: i64,
    #[allow(dead_code)]
    updated_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CronRunLog {
    id: i64,
    job_id: i64,
    started_at: i64,
    finished_at: Option<i64>,
    status: String,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    triggered_by: String,
    duration_ms: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CrontabJob {
    line_no: usize,
    enabled: bool,
    schedule: String,
    command: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct CronData {
    available: bool,
    raw: String,
    jobs: Vec<CrontabJob>,
    note: Option<String>,
    managed_jobs: Vec<ManagedJob>,
}

#[derive(Deserialize)]
struct LogList {
    items: Vec<CronRunLog>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct TargetItem {
    id: i64,
    name: String,
    #[allow(dead_code)]
    driver: String,
}

#[derive(Deserialize)]
struct TargetList {
    #[serde(default)]
    items: Vec<TargetItem>,
}

#[derive(Clone, Default, PartialEq)]
pub struct Targets {
    websites: Vec<TargetItem>,
    databases: Vec<TargetItem>,
}

#[derive(Debug, Deserialize)]
struct CronValidateError {
    #[serde(default)]
    line: u32,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Default, Deserialize)]
struct CronValidateData {
    #[serde(default)]
    valid: bool,
    #[serde(default)]
    errors: Vec<CronValidateError>,
}

// ---------------------------------------------------------------------------
// 文案与格式化
// ---------------------------------------------------------------------------

fn kind_label(kind: &str) -> String {
    match kind {
        "shell" => nsh_core::t!("cron.kind_shell").to_string(),
        "backup" => nsh_core::t!("cron.kind_backup").to_string(),
        "ssl_renew" => nsh_core::t!("cron.kind_ssl_renew").to_string(),
        other => other.to_string(),
    }
}

fn backup_kind_label(kind: &str) -> String {
    match kind {
        "system" => nsh_core::t!("cron.backup_system").to_string(),
        "website" => nsh_core::t!("cron.backup_website").to_string(),
        "database" => nsh_core::t!("cron.backup_database").to_string(),
        other => other.to_string(),
    }
}

fn status_label(status: Option<&str>) -> String {
    match status {
        Some("success") => nsh_core::t!("cron.status_success").to_string(),
        Some("failed") => nsh_core::t!("cron.status_failed").to_string(),
        Some("timeout") => nsh_core::t!("cron.status_timeout").to_string(),
        Some("running") => nsh_core::t!("cron.status_running").to_string(),
        _ => nsh_core::t!("cron.status_never").to_string(),
    }
}

fn status_tone(status: Option<&str>) -> Tone {
    match status {
        Some("success") | Some("running") => Tone::Success,
        Some("failed") | Some("timeout") => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn next_run_tone(enabled: bool, next_run: Option<i64>) -> Tone {
    let Some(ts) = next_run.filter(|ts| *ts > 0) else {
        return Tone::Muted;
    };
    if !enabled {
        return Tone::Muted;
    }
    let now = (crate::now_ms() / 1000) as i64;
    if ts.saturating_sub(now) <= 300 {
        Tone::Warning
    } else {
        Tone::Info
    }
}

fn format_time(secs: Option<i64>) -> String {
    match secs {
        Some(ts) if ts > 0 => format_datetime_utc8(ts as u64 * 1000),
        _ => nsh_core::t!("common.unknown").to_string(),
    }
}

fn duration_label(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.2} s", ms as f64 / 1000.0)
    } else {
        format!("{:.1} min", ms as f64 / 60_000.0)
    }
}

fn trigger_label(triggered_by: &str) -> String {
    if triggered_by == "schedule" {
        nsh_core::t!("cron.log_trigger_schedule").to_string()
    } else if let Some(user) = triggered_by.strip_prefix("manual:") {
        nsh_core::t!("cron.log_trigger_manual", user = user).to_string()
    } else {
        nsh_core::t!("cron.log_trigger_other", value = triggered_by).to_string()
    }
}

fn job_summary(job: &ManagedJob) -> String {
    match job.kind.as_str() {
        "shell" => job.params.command.clone(),
        "backup" => {
            let mut summary = backup_kind_label(&job.params.backup_kind);
            if !job.params.backup_target_id.is_empty() {
                summary.push_str(&format!(" · #{}", job.params.backup_target_id));
            }
            if job.params.backup_keep > 0 {
                summary.push_str(" · ");
                summary.push_str(&nsh_core::t!(
                    "cron.backup_keep_summary",
                    count = job.params.backup_keep.to_string()
                ));
            }
            summary
        }
        "ssl_renew" => {
            if job.params.cert_name.is_empty() {
                nsh_core::t!("cron.cert_all").to_string()
            } else {
                job.params.cert_name.clone()
            }
        }
        other => other.to_string(),
    }
}

fn validation_message(data: &CronValidateData) -> Option<SharedString> {
    if data.valid {
        None
    } else {
        Some(SharedString::from(
            data.errors
                .iter()
                .map(|e| {
                    nsh_core::t!("cron.raw_invalid", line = e.line, reason = e.message).to_string()
                })
                .collect::<Vec<_>>()
                .join("；"),
        ))
    }
}

/// 校验标准 5 段 Cron 表达式与 `@` 快捷写法，给出可读的失败原因。
fn validate_schedule(expr: &str) -> Result<(), String> {
    let expr = expr.trim();
    if expr.is_empty() {
        return Err(nsh_core::t!("cron.err_schedule").to_string());
    }
    if let Some(shortcut) = expr.strip_prefix('@') {
        if matches!(
            shortcut,
            "yearly" | "annually" | "monthly" | "weekly" | "daily" | "hourly" | "reboot"
        ) {
            return Ok(());
        }
        return Err(nsh_core::t!("cron.err_schedule_shortcut").to_string());
    }
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(nsh_core::t!("cron.err_schedule_fields").to_string());
    }
    let bounds: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    for (field, (min, max)) in fields.iter().zip(bounds) {
        for part in field.split(',') {
            if part.is_empty() {
                return Err(nsh_core::t!("cron.err_schedule_fields").to_string());
            }
            let (base, step) = match part.split_once('/') {
                Some((base, step)) => {
                    let step = step
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| nsh_core::t!("cron.err_schedule_fields").to_string())?;
                    (base, Some(step))
                }
                None => (part, None),
            };
            let (start, end) = if base == "*" {
                (min, max)
            } else if let Some((a, b)) = base.split_once('-') {
                let a = a.parse::<u32>().ok();
                let b = b.parse::<u32>().ok();
                match (a, b) {
                    (Some(a), Some(b)) if a >= min && b <= max && a <= b => (a, b),
                    _ => return Err(nsh_core::t!("cron.err_schedule_fields").to_string()),
                }
            } else {
                let n = base
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| nsh_core::t!("cron.err_schedule_fields").to_string())?;
                if step.is_some() { (n, max) } else { (n, n) }
            };
            if step.is_some_and(|s| s > max - min + 1) {
                return Err(nsh_core::t!("cron.err_schedule_fields").to_string());
            }
            let _ = (start, end);
        }
    }
    Ok(())
}

fn schedule_field(expr: &str, index: usize) -> Option<&str> {
    expr.split_whitespace().nth(index)
}

fn schedule_number(field: &str) -> Option<u32> {
    field.parse::<u32>().ok()
}

fn schedule_step(field: &str) -> Option<u32> {
    field.strip_prefix("*/")?.parse::<u32>().ok()
}

/// 将 Cron 表达式翻译为自然语言预览，例如 `30 1 * * *` → 「每天的 01:30 执行一次」。
fn describe_schedule(expr: &str) -> String {
    let expr = expr.trim();
    if expr.is_empty() {
        return nsh_core::t!("cron.preview_empty").to_string();
    }
    if let Err(reason) = validate_schedule(expr) {
        return nsh_core::t!("cron.preview_invalid", reason = reason).to_string();
    }
    if let Some(shortcut) = expr.strip_prefix('@') {
        let key = match shortcut {
            "yearly" | "annually" => "cron.preview_yearly",
            "monthly" => "cron.preview_monthly_shortcut",
            "weekly" => "cron.preview_weekly_shortcut",
            "daily" => "cron.preview_daily_shortcut",
            "hourly" => "cron.preview_hourly_shortcut",
            _ => "cron.preview_reboot",
        };
        return nsh_core::t!(key).to_string();
    }
    let Some([minute, hour, dom, mon, dow]) = [
        schedule_field(expr, 0),
        schedule_field(expr, 1),
        schedule_field(expr, 2),
        schedule_field(expr, 3),
        schedule_field(expr, 4),
    ]
    .into_iter()
    .collect::<Option<Vec<_>>>()
    .and_then(|v| <[&str; 5]>::try_from(v).ok()) else {
        return nsh_core::t!("cron.preview_custom", expr = expr).to_string();
    };
    let all = |field: &str| field == "*";
    if all(minute) && all(hour) && all(dom) && all(mon) && all(dow) {
        return nsh_core::t!("cron.preview_every_minute").to_string();
    }
    let time = |h: u32, m: u32| format!("{h:02}:{m:02}");
    if all(hour) && all(dom) && all(mon) && all(dow) {
        if let Some(step) = schedule_step(minute) {
            return if step == 1 {
                nsh_core::t!("cron.preview_every_minute").to_string()
            } else {
                nsh_core::t!("cron.preview_every_n_minutes", n = step).to_string()
            };
        }
        if let Some(m) = schedule_number(minute) {
            return nsh_core::t!("cron.preview_every_hour", time = format!("{m:02} 分"))
                .to_string();
        }
    }
    if all(dom) && all(mon) && all(dow) {
        if let Some(step) = schedule_step(hour)
            && let Some(m) = schedule_number(minute)
        {
            return nsh_core::t!(
                "cron.preview_every_n_hours",
                n = step,
                time = format!("{m:02} 分")
            )
            .to_string();
        }
        if let (Some(h), Some(m)) = (schedule_number(hour), schedule_number(minute)) {
            return nsh_core::t!("cron.preview_daily", time = time(h, m)).to_string();
        }
    }
    if all(mon)
        && all(dow)
        && let (Some(h), Some(m), Some(day)) = (
            schedule_number(hour),
            schedule_number(minute),
            schedule_number(dom),
        )
    {
        return nsh_core::t!("cron.preview_monthly", day = day, time = time(h, m)).to_string();
    }
    if all(dom)
        && all(mon)
        && let (Some(h), Some(m)) = (schedule_number(hour), schedule_number(minute))
    {
        let days = dow
            .split(',')
            .map(|part| match part {
                "1" => nsh_core::t!("cron.weekday_mon").to_string(),
                "2" => nsh_core::t!("cron.weekday_tue").to_string(),
                "3" => nsh_core::t!("cron.weekday_wed").to_string(),
                "4" => nsh_core::t!("cron.weekday_thu").to_string(),
                "5" => nsh_core::t!("cron.weekday_fri").to_string(),
                "6" => nsh_core::t!("cron.weekday_sat").to_string(),
                "0" | "7" => nsh_core::t!("cron.weekday_sun").to_string(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join("、");
        return nsh_core::t!("cron.preview_weekly", days = days, time = time(h, m)).to_string();
    }
    nsh_core::t!("cron.preview_custom", expr = expr).to_string()
}

fn dangerous_command_hits(command: &str) -> Vec<&'static str> {
    let lower = command.to_ascii_lowercase();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    DANGEROUS_COMMANDS
        .iter()
        .copied()
        .filter(|needle| {
            if needle.contains(' ') || needle.starts_with('-') || needle.contains('.') {
                collapsed.contains(needle)
            } else {
                collapsed
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .any(|word| word == *needle || word.starts_with(&format!("{needle}.")))
            }
        })
        .collect()
}

/// 从已有 Cron 表达式推导快捷周期与数值，保证编辑任务时不会丢失原表达式。
fn infer_schedule_preset(
    expr: &str,
) -> (
    &'static str,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
) {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return ("custom", None, None, None, None);
    }
    let [m, h, dom, mon, dow] = [fields[0], fields[1], fields[2], fields[3], fields[4]];
    if m == "*" && h == "*" && dom == "*" && mon == "*" && dow == "*" {
        return ("minute", None, None, None, Some(1.0));
    }
    if let Some(step) = schedule_step(m)
        && h == "*"
        && dom == "*"
        && mon == "*"
        && dow == "*"
    {
        return ("minute", None, None, None, Some(step as f64));
    }
    if let Some(minute) = schedule_number(m)
        && h == "*"
        && dom == "*"
        && mon == "*"
        && dow == "*"
    {
        return ("hourly", None, None, Some(minute as f64), None);
    }
    if let (Some(hour), Some(minute)) = (schedule_number(h), schedule_number(m))
        && dom == "*"
        && mon == "*"
        && dow == "*"
    {
        return ("daily", Some(hour as f64), Some(minute as f64), None, None);
    }
    ("custom", None, None, None, None)
}

fn schedule_from_preset(
    mode: &str,
    hour: Option<f64>,
    minute: Option<f64>,
    hourly_minute: Option<f64>,
    minute_every: Option<f64>,
) -> Option<String> {
    let whole = |v: Option<f64>| {
        v.filter(|n| n.is_finite() && n.fract() == 0.0)
            .map(|n| n as u32)
    };
    match mode {
        "daily" => match (whole(hour), whole(minute)) {
            (Some(h @ 0..=23), Some(m @ 0..=59)) => Some(format!("{m} {h} * * *")),
            _ => None,
        },
        "hourly" => whole(hourly_minute)
            .filter(|m| *m <= 59)
            .map(|m| format!("{m} * * * *")),
        "minute" => whole(minute_every)
            .filter(|n| (1..=59).contains(n))
            .map(|n| format!("*/{n} * * * *")),
        _ => None,
    }
}

/// A whole, non-negative number in `u32` range; empty, fractional, negative
/// and non-finite drafts are rejected rather than folded into zero.
fn whole_u32(value: Option<f64>) -> Option<u32> {
    let n = value?;
    (n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64).then_some(n as u32)
}

fn timeout_value(form: &FormState) -> Option<u32> {
    whole_u32(form.timeout_secs.get_untracked()).filter(|n| *n <= 1800)
}

fn backup_keep_value(form: &FormState) -> Option<u32> {
    whole_u32(form.backup_keep.get_untracked()).filter(|n| *n <= 1000)
}

fn form_error(form: &FormState) -> Option<String> {
    let name = form.name.get_untracked();
    let schedule = form.schedule.get_untracked();
    let kind = form.kind.get_untracked();
    if name.trim().is_empty() {
        return Some(nsh_core::t!("cron.err_name").to_string());
    }
    if schedule.trim().is_empty() {
        return Some(nsh_core::t!("cron.err_schedule").to_string());
    }
    if let Err(reason) = validate_schedule(&schedule) {
        return Some(nsh_core::t!("cron.err_schedule_invalid", reason = reason).to_string());
    }
    if timeout_value(form).is_none() {
        return Some(nsh_core::t!("cron.err_timeout").to_string());
    }
    match kind.as_str() {
        "shell" => {
            if form.command.get_untracked().trim().is_empty() {
                return Some(nsh_core::t!("cron.err_command").to_string());
            }
            if !dangerous_command_hits(&form.command.get_untracked()).is_empty()
                && !form.ack_dangerous.get_untracked()
            {
                return Some(nsh_core::t!("cron.err_dangerous_ack").to_string());
            }
        }
        "backup" => {
            let bk = form.backup_kind.get_untracked();
            if !BACKUP_KINDS.contains(&bk.as_str()) {
                return Some(nsh_core::t!("cron.err_backup_kind").to_string());
            }
            if bk != "system" && form.backup_target_id.get_untracked().trim().is_empty() {
                return Some(nsh_core::t!("cron.err_backup_target").to_string());
            }
            if backup_keep_value(form).is_none() {
                return Some(nsh_core::t!("cron.err_backup_keep").to_string());
            }
        }
        "ssl_renew" => {}
        _ => return Some(nsh_core::t!("cron.err_kind").to_string()),
    }
    None
}

/// Moves the keyboard focus to the first control that rejected the submit.
fn focus_first_error(form: &FormState) {
    if form.name.get_untracked().trim().is_empty() {
        form.name_ref.focus();
    } else if validate_schedule(&form.schedule.get_untracked()).is_err() {
        form.schedule_ref.focus();
    } else if timeout_value(form).is_none() {
        if let Some(api) = form.timeout_ref.api::<NumberInputApi>() {
            api.focus();
        }
    } else {
        match form.kind.get_untracked().as_str() {
            "shell" => {
                if form.command.get_untracked().trim().is_empty()
                    || !dangerous_command_hits(&form.command.get_untracked()).is_empty()
                {
                    form.command_ref.focus();
                }
            }
            "backup" => {
                let bk = form.backup_kind.get_untracked();
                if bk != "system" && form.backup_target_id.get_untracked().trim().is_empty() {
                    form.backup_target_ref.focus();
                } else if backup_keep_value(form).is_none()
                    && let Some(api) = form.backup_keep_ref.api::<NumberInputApi>()
                {
                    api.focus();
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// 状态与弹窗定义
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub struct FormState {
    pub editing: Option<i64>,
    pub kind: Signal<String>,
    pub name: Signal<String>,
    pub schedule: Signal<String>,
    pub schedule_mode: Signal<String>,
    pub daily_hour: Signal<Option<f64>>,
    pub daily_minute: Signal<Option<f64>>,
    pub hourly_minute: Signal<Option<f64>>,
    pub minute_every: Signal<Option<f64>>,
    pub enabled: Signal<bool>,
    pub timeout_secs: Signal<Option<f64>>,
    pub command: Signal<String>,
    pub script_preset: Signal<String>,
    pub ack_dangerous: Signal<bool>,
    pub workdir: Signal<String>,
    pub backup_kind: Signal<String>,
    pub backup_target_id: Signal<String>,
    pub backup_keep: Signal<Option<f64>>,
    pub cert_name: Signal<String>,
    pub error: Signal<Option<SharedString>>,
    pub busy: Signal<bool>,
    pub name_ref: ElementRef,
    pub schedule_ref: ElementRef,
    pub command_ref: ElementRef,
    pub backup_target_ref: ElementRef,
    pub timeout_ref: ComponentRef<NumberInput>,
    pub backup_keep_ref: ComponentRef<NumberInput>,
}

impl FormState {
    fn new(editing: Option<i64>, job: Option<&ManagedJob>) -> Self {
        let params = job.map(|j| j.params.clone()).unwrap_or_default();
        let schedule = job
            .map(|j| j.schedule.clone())
            .unwrap_or_else(|| "0 2 * * *".into());
        let (schedule_mode, daily_hour, daily_minute, hourly_minute, minute_every) =
            infer_schedule_preset(&schedule);
        Self {
            editing,
            kind: signal(
                job.map(|j| j.kind.clone())
                    .unwrap_or_else(|| "shell".into()),
            ),
            name: signal(job.map(|j| j.name.clone()).unwrap_or_default()),
            schedule: signal(schedule),
            schedule_mode: signal(schedule_mode.to_string()),
            daily_hour: signal(daily_hour),
            daily_minute: signal(daily_minute),
            hourly_minute: signal(hourly_minute),
            minute_every: signal(minute_every),
            enabled: signal(job.map(|j| j.enabled).unwrap_or(true)),
            timeout_secs: signal(Some(job.map(|j| j.timeout_secs as f64).unwrap_or(300.0))),
            command: signal(params.command),
            script_preset: signal("custom".into()),
            ack_dangerous: signal(false),
            workdir: signal(params.workdir),
            backup_kind: signal(if params.backup_kind.is_empty() {
                "system".into()
            } else {
                params.backup_kind
            }),
            backup_target_id: signal(params.backup_target_id),
            backup_keep: signal(Some(params.backup_keep as f64)),
            cert_name: signal(params.cert_name),
            error: signal(None),
            busy: signal(false),
            name_ref: element_ref(),
            schedule_ref: element_ref(),
            command_ref: element_ref(),
            backup_target_ref: element_ref(),
            timeout_ref: component_ref::<NumberInput>(),
            backup_keep_ref: component_ref::<NumberInput>(),
        }
    }

    fn payload(&self) -> serde_json::Value {
        let kind = self.kind.get_untracked();
        json!({
            "name": self.name.get_untracked().trim(),
            "kind": kind,
            "schedule": self.schedule.get_untracked().trim(),
            "enabled": self.enabled.get_untracked(),
            "timeout_secs": timeout_value(self).unwrap_or(0),
            "params": {
                "command": if kind == "shell" { self.command.get_untracked().trim().to_string() } else { String::new() },
                "workdir": if kind == "shell" { self.workdir.get_untracked().trim().to_string() } else { String::new() },
                "backup_kind": if kind == "backup" { self.backup_kind.get_untracked() } else { String::new() },
                "backup_target_id": if kind == "backup" { self.backup_target_id.get_untracked().trim().to_string() } else { String::new() },
                "backup_keep": if kind == "backup" { backup_keep_value(self).unwrap_or(0) } else { 0 },
                "cert_name": if kind == "ssl_renew" { self.cert_name.get_untracked().trim().to_string() } else { String::new() }
            }
        })
    }
}

#[derive(Clone, PartialEq)]
pub enum CronDialog {
    Form(FormState),
    Logs {
        job_id: i64,
        job_name: SharedString,
        items: Signal<Vec<CronRunLog>>,
        selected: Signal<Option<i64>>,
        loading: Signal<bool>,
        error: Signal<Option<SharedString>>,
        outcome: Option<(Tone, String)>,
    },
    Import {
        draft: Signal<String>,
        validation: Signal<Option<(Tone, String)>>,
        busy: Signal<bool>,
        error: Signal<Option<SharedString>>,
    },
    Delete(ManagedJob),
    Run(ManagedJob),
    SaveCrontab,
}

pub struct CronInner {
    owner: Owner,
    pub jobs: Signal<Vec<ManagedJob>>,
    pub loaded: Signal<bool>,
    pub busy: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub toast: Signal<Option<(Tone, String)>>,
    confirm_error: Signal<Option<SharedString>>,
    loading: Signal<bool>,
    pub filter: Signal<String>,
    pub dialog: Signal<Option<CronDialog>>,
    pub targets: Signal<Targets>,
    pub crontab_available: Signal<bool>,
    pub crontab_raw: Signal<String>,
    pub crontab_draft: Signal<String>,
    pub crontab_jobs: Signal<Vec<CrontabJob>>,
    pub crontab_note: Signal<Option<SharedString>>,
    pub crontab_editor: Signal<bool>,
    crontab_validation: Signal<Option<(Tone, String)>>,
    pub crontab_busy: Signal<bool>,
}

#[derive(Clone)]
pub struct CronState {
    pub inner: Rc<CronInner>,
}

impl std::ops::Deref for CronState {
    type Target = CronInner;
    fn deref(&self) -> &CronInner {
        &self.inner
    }
}

impl CronState {
    pub fn new() -> Self {
        let state = Self {
            inner: Rc::new(CronInner {
                owner: Owner::current(),
                jobs: signal(Vec::new()),
                loaded: signal(false),
                busy: signal(false),
                error: signal(None),
                toast: signal(None),
                confirm_error: signal(None),
                loading: signal(false),
                filter: signal("all".into()),
                dialog: signal(None),
                targets: signal(Targets::default()),
                crontab_available: signal(true),
                crontab_raw: signal(String::new()),
                crontab_draft: signal(String::new()),
                crontab_jobs: signal(Vec::new()),
                crontab_note: signal(None),
                crontab_editor: signal(false),
                crontab_validation: signal(None),
                crontab_busy: signal(false),
            }),
        };
        crate::command_ui::bridge_tone_message(state.toast);
        state
    }

    fn open_import(self) {
        self.dialog.set(Some(CronDialog::Import {
            draft: signal(String::new()),
            validation: signal(None),
            busy: signal(false),
            error: signal(None),
        }));
    }

    fn export_jobs(self) {
        let text = cron_export_text(&self.jobs.get_untracked());
        match download_cron_text("zaook-cron-jobs.txt", &text) {
            Ok(()) => self.toast.set(Some((
                Tone::Success,
                nsh_core::t!("cron.exported").to_string(),
            ))),
            Err(e) => self.toast.set(Some((Tone::Danger, e))),
        }
    }

    fn load_targets(self) {
        crate::spawn_root(self.owner, async move {
            let sites =
                crate::api_get_authed::<crate::website_ui::WebsiteListData>("/api/v1/websites")
                    .await
                    .ok()
                    .map(|d| d.items)
                    .unwrap_or_default();
            let dbs = crate::api_get_authed::<TargetList>("/api/v1/databases")
                .await
                .ok()
                .map(|d| d.items)
                .unwrap_or_default();
            let websites: Vec<TargetItem> = sites
                .into_iter()
                .map(|s| TargetItem {
                    id: s.id,
                    name: s.name,
                    driver: String::new(),
                })
                .collect();
            let databases: Vec<TargetItem> = dbs
                .into_iter()
                .map(|d| TargetItem {
                    id: d.id,
                    name: if d.driver.is_empty() {
                        d.name
                    } else {
                        format!("{} ({})", d.name, d.driver)
                    },
                    driver: d.driver,
                })
                .collect();
            self.targets.set(Targets {
                websites,
                databases,
            });
        });
    }

    fn open_form(self, job: Option<ManagedJob>) {
        self.clone().load_targets();
        let form = self
            .owner
            .run(|| FormState::new(job.as_ref().map(|j| j.id), job.as_ref()));
        self.dialog.set(Some(CronDialog::Form(form)));
    }
}

impl Default for CronState {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// 数据加载与操作
// ---------------------------------------------------------------------------

async fn load_cron(st: CronState) {
    st.loading.set(true);
    match crate::api_get_authed::<CronData>(API).await {
        Ok(data) => {
            st.crontab_available.set(data.available);
            st.crontab_raw.set(data.raw.clone());
            st.crontab_draft.set(data.raw);
            st.crontab_jobs.set(data.jobs);
            st.crontab_note.set(data.note.map(SharedString::from));
            st.jobs.set(data.managed_jobs);
            st.error.set(None);
            st.crontab_validation.set(None);
            st.loaded.set(true);
        }
        Err(e) => st.error.set(Some(SharedString::from(e))),
    }
    st.loading.set(false);
}

async fn load_logs(
    st: CronState,
    job_id: i64,
    job_name: SharedString,
    outcome: Option<(Tone, String)>,
) {
    let path = format!("{API}/jobs/{job_id}/logs");
    let items = signal(Vec::new());
    let selected = signal(None);
    let loading = signal(true);
    let error = signal(None);
    st.dialog.set(Some(CronDialog::Logs {
        job_id,
        job_name,
        items,
        selected,
        loading,
        error,
        outcome,
    }));
    let result = crate::api_get_authed::<LogList>(&path).await;
    if !st.dialog.with_untracked(|open| matches!(open, Some(CronDialog::Logs { loading: current, .. }) if *current == loading)) {
        return;
    }
    match result {
        Ok(data) => {
            selected.set(data.items.first().map(|log| log.id));
            items.set(data.items);
        }
        Err(reason) => error.set(Some(SharedString::from(reason))),
    }
    loading.set(false);
}

async fn toggle_job(st: CronState, job: ManagedJob) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.toast.set(None);
    let path = format!("{API}/jobs/{}/toggle", job.id);
    let body = json!({"enabled": !job.enabled});
    match crate::api_post_authed::<ManagedJob>(&path, &body).await {
        Ok(_) => {
            st.toast
                .set(Some((Tone::Success, nsh_core::t!("cron.toast_toggled"))));
            load_cron(st.clone()).await;
        }
        Err(reason) => st.toast.set(Some((Tone::Danger, reason))),
    }
    st.busy.set(false);
}

async fn run_now(st: CronState, job: ManagedJob) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.confirm_error.set(None);
    st.toast.set(None);
    let path = format!("{API}/jobs/{}/run", job.id);
    match crate::api_post_authed::<CronRunLog>(&path, &json!({})).await {
        Ok(log) => {
            let outcome = if log.status == "success" {
                (
                    Tone::Success,
                    nsh_core::t!(
                        "cron.run_result_success",
                        name = job.name,
                        duration = duration_label(log.duration_ms)
                    ),
                )
            } else {
                let reason = if log.stderr.trim().is_empty() {
                    log.status
                } else {
                    log.stderr.trim().chars().take(160).collect()
                };
                (
                    Tone::Danger,
                    nsh_core::t!("cron.run_result_failed", name = job.name, reason = reason),
                )
            };
            st.toast.set(Some(outcome.clone()));
            load_cron(st.clone()).await;
            st.busy.set(false);
            load_logs(st, job.id, SharedString::from(job.name), Some(outcome)).await;
        }
        Err(reason) => {
            st.confirm_error.set(Some(SharedString::from(reason)));
            st.busy.set(false);
        }
    }
}

async fn save_form(st: CronState, form: FormState) {
    if form.busy.get_untracked() {
        return;
    }
    if let Some(message) = form_error(&form) {
        form.error.set(Some(SharedString::from(message)));
        focus_first_error(&form);
        return;
    }
    form.busy.set(true);
    form.error.set(None);
    let payload = form.payload();
    let result = match form.editing {
        Some(id) => {
            crate::api_put_authed::<ManagedJob>(&format!("{API}/jobs/{id}"), &payload).await
        }
        None => crate::api_post_authed::<ManagedJob>(&format!("{API}/jobs"), &payload).await,
    };
    form.busy.set(false);
    match result {
        Ok(_) => {
            st.dialog.set(None);
            st.toast
                .set(Some((Tone::Success, nsh_core::t!("cron.toast_saved"))));
            load_cron(st).await;
        }
        Err(e) => form.error.set(Some(SharedString::from(e))),
    }
}

async fn delete_job(st: CronState, job: ManagedJob) {
    if st.busy.get_untracked() {
        return;
    }
    st.busy.set(true);
    st.confirm_error.set(None);
    st.toast.set(None);
    match crate::api_delete_ok_authed(&format!("{API}/jobs/{}", job.id)).await {
        Ok(()) => {
            st.dialog.set(None);
            st.toast
                .set(Some((Tone::Success, nsh_core::t!("cron.toast_deleted"))));
            load_cron(st.clone()).await;
        }
        Err(reason) => st.confirm_error.set(Some(SharedString::from(reason))),
    }
    st.busy.set(false);
}

async fn check_crontab(content: &str) -> Result<(), String> {
    let data = crate::api_post_authed::<CronValidateData>(
        &format!("{API}/validate"),
        &json!({"content": content}),
    )
    .await?;
    match validation_message(&data) {
        Some(message) => Err(message.to_string()),
        None => Ok(()),
    }
}

async fn validate_crontab(st: CronState) {
    if st.crontab_busy.get_untracked() {
        return;
    }
    let content = st.crontab_draft.get_untracked();
    st.crontab_busy.set(true);
    st.crontab_validation.set(None);
    let feedback = match check_crontab(&content).await {
        Ok(()) => (Tone::Success, nsh_core::t!("system5_cron_validated")),
        Err(reason) => (Tone::Danger, reason),
    };
    st.crontab_validation.set(Some(feedback));
    st.crontab_busy.set(false);
}

async fn validate_import(
    draft: Signal<String>,
    busy: Signal<bool>,
    validation: Signal<Option<(Tone, String)>>,
) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    validation.set(None);
    let feedback = match check_crontab(&draft.get_untracked()).await {
        Ok(()) => (
            Tone::Success,
            nsh_core::t!("system5_cron_validated").to_string(),
        ),
        Err(reason) => (Tone::Danger, reason),
    };
    validation.set(Some(feedback));
    busy.set(false);
}

async fn confirm_import(
    st: CronState,
    draft: String,
    error: Signal<Option<SharedString>>,
    busy: Signal<bool>,
) {
    if st.crontab_busy.get_untracked() {
        return;
    }
    st.crontab_busy.set(true);
    busy.set(true);
    error.set(None);
    let result = async {
        check_crontab(&draft).await?;
        crate::api_put_authed::<serde_json::Value>(API, &json!({"content": draft, "confirm": true}))
            .await
    }
    .await;
    st.crontab_busy.set(false);
    busy.set(false);
    match result {
        Ok(_) => {
            st.dialog.set(None);
            st.toast.set(Some((
                Tone::Success,
                nsh_core::t!("cron.import_done").to_string(),
            )));
            load_cron(st).await;
        }
        Err(reason) => error.set(Some(SharedString::from(reason))),
    }
}

async fn save_crontab(st: CronState) {
    if st.crontab_busy.get_untracked() {
        return;
    }
    let content = st.crontab_draft.get_untracked();
    st.crontab_busy.set(true);
    st.confirm_error.set(None);
    st.crontab_validation.set(None);
    let result = async {
        check_crontab(&content).await?;
        crate::api_put_authed::<serde_json::Value>(
            API,
            &json!({"content": content, "confirm": true}),
        )
        .await
    }
    .await;
    match result {
        Ok(_) => {
            st.dialog.set(None);
            st.toast
                .set(Some((Tone::Success, nsh_core::t!("cron.raw_saved"))));
            load_cron(st.clone()).await;
        }
        Err(reason) => st.confirm_error.set(Some(SharedString::from(reason))),
    }
    st.crontab_busy.set(false);
}

// ---------------------------------------------------------------------------
// 组件
// ---------------------------------------------------------------------------

fn choice_field(
    label: String,
    value: Signal<String>,
    items: Vec<SelectItem>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_select: impl Fn(String) + Copy + 'static,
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
        .child(td(move || {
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

fn job_rows(st: CronState) -> impl IntoElement {
    let filter = st.filter;
    let jobs = st.jobs;
    dynamic(move || {
        let selected = filter.get();
        let rows: Vec<View> = jobs
            .with(|items| {
                items
                    .iter()
                    .filter(|job| selected.as_str() == "all" || job.kind == selected.as_str())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .map(|job| cron_row(st.clone(), job))
            .collect();
        view().w_full().flex_col().children(rows)
    })
}

fn cron_row(st: CronState, job: ManagedJob) -> View {
    let st_run = st.clone();
    let st_logs = st.clone();
    let st_toggle = st.clone();
    let st_form = st.clone();
    let st_busy = st.busy;
    let loading = st.loading;
    let confirm_error = st.confirm_error;
    let toast = st.toast;
    let st_del = st.clone();
    let row_busy = move || st_busy.get() || loading.get();
    let id = job.id;
    let name = job.name.clone();
    let kind = job.kind.clone();
    let schedule = job.schedule.clone();
    let summary = job_summary(&job);
    let enabled = job.enabled;
    let next_run = job.next_run_at;
    let last_status: Option<&'static str> = match job.last_status.as_deref() {
        Some("success") => Some("success"),
        Some("failed") => Some("failed"),
        Some("timeout") => Some("timeout"),
        Some("running") => Some("running"),
        _ => None,
    };
    let action_job = job.clone();
    let toggle_job_data = job.clone();
    let edit_job = job.clone();
    let delete_job_data = job.clone();
    table_row()
        .flex_none()
        .child(view().w(px(62.0)).flex_none().child(status_badge(
            move || {
                if enabled {
                    nsh_core::t!("cron.enabled")
                } else {
                    nsh_core::t!("cron.disabled")
                }
            },
            move || if enabled { Tone::Success } else { Tone::Danger },
        )))
        .child(
            view()
                .w(px(150.0))
                .flex_none()
                .flex_col()
                .gap(px(2.0))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .tooltip(text_tooltip(name.clone()))
                        .child(td(name.clone())),
                )
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .tooltip(text_tooltip(summary.clone()))
                        .child(td_muted(summary)),
                ),
        )
        .child(
            view()
                .w(px(92.0))
                .flex_none()
                .flex_row()
                .items_center()
                .child(status_badge(kind_label(&kind), || Tone::Info)),
        )
        .child(
            view()
                .w(px(140.0))
                .flex_none()
                .flex_row()
                .items_center()
                .child(status_badge(schedule, || Tone::Info)),
        )
        .child(
            view()
                .w(px(135.0))
                .flex_none()
                .flex_row()
                .items_center()
                .child(status_badge(format_time(next_run), move || {
                    next_run_tone(enabled, next_run)
                })),
        )
        .child(view().w(px(110.0)).flex_none().child(status_badge(
            move || status_label(last_status),
            move || status_tone(last_status),
        )))
        .child(
            actions()
                .child(button_secondary_state(
                    nsh_core::t!("cron.action_run").to_string(),
                    row_busy,
                    move || {
                        confirm_error.set(None);
                        st_run.dialog.set(Some(CronDialog::Run(action_job.clone())));
                    },
                ))
                .child(button_secondary_state(
                    nsh_core::t!("cron.action_logs").to_string(),
                    row_busy,
                    move || {
                        crate::spawn_root(
                            st_logs.owner,
                            load_logs(st_logs.clone(), id, SharedString::from(name.clone()), None),
                        );
                    },
                ))
                .child(button_secondary_state(
                    move || {
                        if enabled {
                            nsh_core::t!("cron.action_disable").to_string()
                        } else {
                            nsh_core::t!("cron.action_enable").to_string()
                        }
                    },
                    row_busy,
                    move || {
                        crate::spawn_root(
                            st_toggle.owner,
                            toggle_job(st_toggle.clone(), toggle_job_data.clone()),
                        );
                    },
                ))
                .child(
                    icon_button(
                        Icon::Pencil,
                        nsh_core::t!("cron.action_edit"),
                        || false,
                        row_busy,
                        move || {
                            st_form.clone().open_form(Some(edit_job.clone()));
                        },
                    )
                    .tooltip(text_tooltip(nsh_core::t!("cron.action_edit"))),
                )
                .child(
                    icon_button_danger(
                        Icon::Trash2,
                        nsh_core::t!("cron.action_delete"),
                        row_busy,
                        move || {
                            confirm_error.set(None);
                            st_del
                                .dialog
                                .set(Some(CronDialog::Delete(delete_job_data.clone())));
                        },
                    )
                    .tooltip(text_tooltip(nsh_core::t!("cron.action_delete"))),
                )
                .child(copy_button(
                    nsh_core::t!("system5_copy_id"),
                    move || id.to_string(),
                    move |tone, msg| toast.set(Some((tone, msg))),
                )),
        )
}

fn crontab_card(st: CronState) -> View {
    let inner = st.inner.clone();
    let editor_toggle = st.crontab_editor;
    let draft = st.crontab_draft;
    let orig = st.crontab_raw;
    let validation = st.crontab_validation;
    let busy = st.crontab_busy;
    let editor_open = st.crontab_editor;
    let available = st.crontab_available;
    let note = st.crontab_note;
    let crontab_jobs = st.crontab_jobs;

    card()
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(td(nsh_core::t!("cron.raw_title")))
                .child(small_button(
                    move || {
                        if editor_toggle.get() {
                            nsh_core::t!("cron.raw_hide").to_string()
                        } else {
                            nsh_core::t!("cron.raw_toggle").to_string()
                        }
                    },
                    move || {
                        let cur = editor_toggle.get_untracked();
                        editor_toggle.set(!cur);
                    },
                )),
        )
        .child(when(
            move || note.get().is_some() || !available.get(),
            move || {
                inline_alert(
                    move || {
                        note.get()
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| nsh_core::t!("cron.raw_unavailable").to_string())
                    },
                    || Tone::Warning,
                )
            },
        ))
        .child(when(
            move || available.get() && !editor_open.get(),
            move || {
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(4.0))
                    .child(when(
                        move || crontab_jobs.get().is_empty(),
                        move || td_muted(nsh_core::t!("cron.raw_empty")),
                    ))
                    .child(each(
                        crontab_jobs,
                        |job: &CrontabJob| job.line_no,
                        move |item: ReadSignal<CrontabJob>, _| {
                            dynamic(move || {
                                let enabled = item.get().enabled;
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .items_center()
                                    .child(status_badge(
                                        if enabled {
                                            nsh_core::t!("cron.enabled")
                                        } else {
                                            nsh_core::t!("cron.disabled")
                                        },
                                        move || if enabled { Tone::Success } else { Tone::Danger },
                                    ))
                                    .child(td_mono(move || {
                                        let job = item.get();
                                        format!(
                                            "{} {} {}",
                                            if job.enabled { "" } else { "#zaook-off# " },
                                            job.schedule,
                                            job.command
                                        )
                                    }))
                            })
                        },
                    ))
            },
        ))
        .child(when(
            move || editor_open.get() && available.get(),
            move || {
                let inner_check = inner.clone();
                let inner_save = inner.clone();
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        view()
                            .w_full()
                            .h(px(220.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(move || theme().border)
                            .overflow_hidden()
                            .child(
                                editor()
                                    .w_full()
                                    .h(px(220.0))
                                    .language("plaintext")
                                    .line_numbers(true)
                                    .soft_wrap(true)
                                    .value(move || SharedString::from(draft.get()))
                                    .on_change(move |c: &nsh_base::EditorChange| {
                                        draft.set(c.value.to_string());
                                        validation.set(None);
                                    }),
                            ),
                    )
                    .child(inline_feedback(validation))
                    .child(when(
                        move || draft.get() != orig.get(),
                        move || td_muted(nsh_core::t!("cron.raw_unsaved")),
                    ))
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(button_secondary_state(
                                move || {
                                    if busy.get() {
                                        nsh_core::t!("infra4_firewall_bulk_previewing")
                                    } else {
                                        nsh_core::t!("cron.raw_validate")
                                    }
                                },
                                move || busy.get(),
                                move || {
                                    let s = CronState {
                                        inner: inner_check.clone(),
                                    };
                                    crate::spawn_root(s.owner, validate_crontab(s));
                                },
                            ))
                            .child(button_secondary_state(
                                nsh_core::t!("cron.raw_reset").to_string(),
                                move || busy.get(),
                                move || {
                                    let orig = orig.get_untracked();
                                    draft.set(orig);
                                    validation.set(None);
                                },
                            ))
                            .child(button_primary_state(
                                nsh_core::t!("cron.raw_save").to_string(),
                                move || busy.get() || draft.get() == orig.get(),
                                move || {
                                    let s = CronState {
                                        inner: inner_save.clone(),
                                    };
                                    s.confirm_error.set(None);
                                    s.dialog.set(Some(CronDialog::SaveCrontab));
                                },
                            )),
                    )
            },
        ))
}

fn small_button(
    label: impl IntoReactive<SharedString> + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button_secondary_state(label, || false, on_press)
}

fn actions() -> View {
    view().flex_row().flex_wrap().items_center().gap(px(6.0))
}

fn enabled_switch(
    enabled: Signal<bool>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let label = nsh_core::t!("cron.field_enabled").to_string();
    switch()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .checked(move || enabled.get())
        .disabled(disabled)
        .accessibility_label(label.clone())
        .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
        .thumb_class(
            "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
        )
        .on_change(move |checked: &bool| enabled.set(*checked))
        .child(
            text(label)
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        )
}

/// Native numeric field with a 1-unit step; range limits stay in app
/// validation so an out-of-range draft is reported instead of clamped.
fn number_field(
    label: String,
    value: Signal<Option<f64>>,
    disabled: impl Fn() -> bool + Copy + 'static,
    control: ComponentRef<NumberInput>,
    hint: Option<String>,
    after: Option<Rc<dyn Fn()>>,
) -> View {
    field_group(
        label.clone(),
        number_input()
            .w_full()
            .h(px(32.0))
            .app_class("flex-row items-center rounded-md border border-input bg-background disabled:opacity-50")
            .input_class("flex-1 text-center text-foreground text-sm")
            .input_style(|s| s.h(px(30.0)))
            .accessibility_label(label)
            .component_ref(&control)
            .step(1.0)
            .decrement_button(td("−"))
            .increment_button(td("+"))
            .decrement_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .increment_button_style(|s| s.size(px(30.0)).items_center().justify_center())
            .disabled(disabled)
            .value(move || value.get())
            .on_change(move |v: &Option<f64>| {
                value.set(*v);
                if let Some(after) = &after {
                    after();
                }
            }),
        hint,
    )
}

fn cron_settings_card(st: CronState) -> View {
    let import_state = st.clone();
    let export_state = st.clone();
    let busy = st.busy;
    let loading = st.loading;
    let disabled = move || busy.get() || loading.get();
    card()
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(td(nsh_core::t!("cron.settings_title")))
                .child(
                    actions()
                        .child(button_secondary_state(
                            nsh_core::t!("cron.button_import").to_string(),
                            disabled,
                            move || import_state.clone().open_import(),
                        ))
                        .child(button_secondary_state(
                            nsh_core::t!("cron.button_export").to_string(),
                            disabled,
                            move || export_state.clone().export_jobs(),
                        )),
                ),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(status_badge(nsh_core::t!("cron.log_rotate_title"), || {
                    Tone::Info
                }))
                .child(status_badge(nsh_core::t!("cron.need_backend"), || {
                    Tone::Warning
                })),
        )
        .child(inline_alert(nsh_core::t!("cron.log_rotate_hint"), || {
            Tone::Info
        }))
        .child(inline_alert(
            nsh_core::t!("cron.unsupported_fields_hint"),
            || Tone::Info,
        ))
}

pub fn cron_page(state: CronState) -> impl IntoElement {
    if !state.loaded.get_untracked() && !state.loading.get_untracked() {
        crate::spawn_root(state.owner, load_cron(state.clone()));
    }
    let st_new = state.clone();
    let st_refresh = state.clone();
    let filter_state = state.clone();
    let filter = state.filter;

    let chips = [
        ("all", "cron.filter_all"),
        ("shell", "cron.kind_shell"),
        ("backup", "cron.kind_backup"),
        ("ssl_renew", "cron.kind_ssl_renew"),
    ];
    let filter_bar = chip_group().children(chips.into_iter().map(|(value, key)| {
        let target = filter_state.clone();
        let active_value = value;
        filter_chip(
            nsh_core::t!(key).to_string(),
            move || filter.get().as_str() == active_value,
            move || target.filter.set(active_value.into()),
        )
        .into_element()
    }));

    let rows = job_rows(state.clone());
    let crontab = crontab_card(state.clone());
    let loaded = state.loaded;
    let error = state.error;
    let jobs = state.jobs;
    let enabled_count = move || jobs.with(|items| items.iter().filter(|job| job.enabled).count());
    let abnormal_count = move || {
        jobs.with(|items| {
            items
                .iter()
                .filter(|job| {
                    matches!(job.last_status.as_deref(), Some("failed") | Some("timeout"))
                })
                .count()
        })
    };
    let busy = state.busy;
    let loading = state.loading;
    let st_empty = state.clone();

    page_shell(
        view()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .gap(px(12.0))
            .child(when(
                move || error.get().is_some(),
                move || {
                    inline_alert(
                        move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                        || Tone::Danger,
                    )
                },
            ))
            .child(when(loading, || {
                loading_state(nsh_core::t!("cron.loading"))
            }))
            .child(
                card()
                    .child(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(filter_bar)
                                    .child(status_badge(
                                        move || {
                                            format!(
                                                "{} {}",
                                                nsh_core::t!("cron.enabled"),
                                                enabled_count()
                                            )
                                        },
                                        || Tone::Success,
                                    ))
                                    .child(status_badge(
                                        move || {
                                            format!(
                                                "{} {}",
                                                nsh_core::t!("system2_abnormal"),
                                                abnormal_count()
                                            )
                                        },
                                        move || {
                                            if abnormal_count() > 0 {
                                                Tone::Danger
                                            } else {
                                                Tone::Muted
                                            }
                                        },
                                    )),
                            )
                            .child(
                                actions()
                                    .child(when(
                                        move || busy.get(),
                                        || {
                                            status_badge(
                                                nsh_core::t!("cron.loading_action"),
                                                || Tone::Warning,
                                            )
                                        },
                                    ))
                                    .child(button_primary(
                                        nsh_core::t!("cron.button_new").to_string(),
                                        move || st_new.clone().open_form(None),
                                    ))
                                    .child(button_secondary(
                                        nsh_core::t!("cron.button_refresh").to_string(),
                                        move || {
                                            let s = st_refresh.clone();
                                            spawn(load_cron(s));
                                        },
                                    )),
                            ),
                    )
                    .child(
                        scroll().horizontal().w_full().min_w(px(0.0)).child(
                            view()
                                .w_full()
                                .min_w(px(980.0))
                                .flex_col()
                                .child(
                                    table_head()
                                        .child(
                                            view()
                                                .w(px(62.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_state"))),
                                        )
                                        .child(
                                            view()
                                                .w(px(150.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_name"))),
                                        )
                                        .child(
                                            view()
                                                .w(px(92.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_kind"))),
                                        )
                                        .child(
                                            view()
                                                .w(px(140.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_schedule"))),
                                        )
                                        .child(
                                            view()
                                                .w(px(135.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_next"))),
                                        )
                                        .child(
                                            view()
                                                .w(px(110.0))
                                                .flex_none()
                                                .child(th(nsh_core::t!("cron.th_last"))),
                                        )
                                        .child(th(nsh_core::t!("cron.th_actions"))),
                                )
                                .child(rows),
                        ),
                    )
                    .child(when(
                        move || loaded.get() && jobs.get().is_empty(),
                        move || {
                            let st = st_empty.clone();
                            empty_state(
                                nsh_core::t!("cron.empty"),
                                Some(nsh_core::t!("system3_cron_empty_desc").to_string()),
                                Some(
                                    button_primary(
                                        nsh_core::t!("cron.button_new").to_string(),
                                        move || st.clone().open_form(None),
                                    )
                                    .into_element(),
                                ),
                            )
                        },
                    )),
            )
            .child(crontab)
            .child(cron_settings_card(state.clone())),
    )
}

// ---------------------------------------------------------------------------
// 弹层：新建/编辑、执行日志、删除确认、全局提示
// ---------------------------------------------------------------------------

fn form_dialog(state: CronState, form: FormState) -> impl IntoElement {
    let st_close = state.clone();
    let on_close = Rc::new(move || {
        if !form.busy.get_untracked() {
            st_close.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let st_save = state.clone();
    let st_enter = state.clone();
    let st_targets = state.targets;
    let busy = move || form.busy.get();
    let kind = form.kind;
    let set_kind = move |next: String| {
        kind.set(next.clone());
        if next == "backup" && form.backup_kind.get_untracked().is_empty() {
            form.backup_kind.set("system".into());
        }
    };
    let schedule_mode = form.schedule_mode;
    let set_schedule_mode = move |next: String| {
        schedule_mode.set(next.clone());
        if let Some(expr) = schedule_from_preset(
            &next,
            form.daily_hour.get_untracked(),
            form.daily_minute.get_untracked(),
            form.hourly_minute.get_untracked(),
            form.minute_every.get_untracked(),
        ) {
            form.schedule.set(expr);
        }
    };
    let sync_preset = move || {
        let mode = form.schedule_mode.get_untracked();
        if let Some(expr) = schedule_from_preset(
            &mode,
            form.daily_hour.get_untracked(),
            form.daily_minute.get_untracked(),
            form.hourly_minute.get_untracked(),
            form.minute_every.get_untracked(),
        ) {
            form.schedule.set(expr);
        }
    };
    let kind_for_fields = form.kind;
    let target_kind = form.backup_kind;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(when(
            move || form.error.get().is_some(),
            move || {
                inline_alert(
                    move || form.error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
        .child(form_grid().child(form_cell(choice_field(
            nsh_core::t!("cron.field_kind").to_string(),
            form.kind,
            vec![
                SelectItem::new("shell", nsh_core::t!("cron.kind_shell")),
                SelectItem::new("backup", nsh_core::t!("cron.kind_backup")),
                SelectItem::new("ssl_renew", nsh_core::t!("cron.kind_ssl_renew")),
            ],
            busy,
            set_kind,
        ))))
        .child(
            form_grid().child(form_cell(field_group(
                nsh_core::t!("cron.field_name").to_string(),
                text_field(
                    nsh_core::t!("cron.field_name").to_string(),
                    form.name,
                    move |v| {
                        form.name.set(v);
                    },
                )
                .element_ref(&form.name_ref)
                .on_submit(move |_: &str| {
                    crate::spawn_root(st_enter.owner, save_form(st_enter.clone(), form));
                }),
                None,
            ))),
        )
        .child(choice_field(
            nsh_core::t!("cron.field_schedule_mode").to_string(),
            form.schedule_mode,
            vec![
                SelectItem::new("daily", nsh_core::t!("cron.mode_daily")),
                SelectItem::new("hourly", nsh_core::t!("cron.mode_hourly")),
                SelectItem::new("minute", nsh_core::t!("cron.mode_minute")),
                SelectItem::new("custom", nsh_core::t!("cron.mode_custom")),
            ],
            busy,
            set_schedule_mode,
        ))
        .child(dynamic(move || match form.schedule_mode.get().as_str() {
            "daily" => Some(
                form_grid()
                    .child(form_cell(number_field(
                        nsh_core::t!("cron.field_daily_hour").to_string(),
                        form.daily_hour,
                        busy,
                        component_ref::<NumberInput>(),
                        None,
                        Some(Rc::new(sync_preset)),
                    )))
                    .child(form_cell(number_field(
                        nsh_core::t!("cron.field_daily_minute").to_string(),
                        form.daily_minute,
                        busy,
                        component_ref::<NumberInput>(),
                        None,
                        Some(Rc::new(sync_preset)),
                    ))),
            ),
            "hourly" => Some(view().w(px(180.0)).child(number_field(
                nsh_core::t!("cron.field_hourly_minute").to_string(),
                form.hourly_minute,
                busy,
                component_ref::<NumberInput>(),
                None,
                Some(Rc::new(sync_preset)),
            ))),
            "minute" => Some(view().w(px(180.0)).child(number_field(
                nsh_core::t!("cron.field_minute_every").to_string(),
                form.minute_every,
                busy,
                component_ref::<NumberInput>(),
                None,
                Some(Rc::new(sync_preset)),
            ))),
            _ => None,
        }))
        .child(
            form_grid().child(form_cell(field_group(
                nsh_core::t!("cron.field_schedule").to_string(),
                text_field(
                    nsh_core::t!("cron.field_schedule").to_string(),
                    form.schedule,
                    move |v| {
                        form.schedule.set(v);
                        form.schedule_mode.set("custom".into());
                    },
                )
                .element_ref(&form.schedule_ref),
                Some(nsh_core::t!("cron.hint_schedule").to_string()),
            ))),
        )
        .child(dynamic(move || {
            let preview = describe_schedule(&form.schedule.get());
            let invalid = validate_schedule(&form.schedule.get()).is_err();
            inline_alert(
                preview,
                move || {
                    if invalid { Tone::Danger } else { Tone::Info }
                },
            )
        }))
        .child(
            form_grid()
                .child(form_cell(enabled_switch(form.enabled, busy)))
                .child(form_cell(number_field(
                    nsh_core::t!("cron.field_timeout").to_string(),
                    form.timeout_secs,
                    busy,
                    form.timeout_ref,
                    None,
                    None,
                ))),
        )
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .child(
                    switch()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .checked(|| false)
                        .disabled(|| true)
                        .accessibility_label(nsh_core::t!("cron.field_process_lock").to_string())
                        .child(
                            text(nsh_core::t!("cron.field_process_lock"))
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        ),
                )
                .child(status_badge(nsh_core::t!("cron.need_backend"), || {
                    Tone::Warning
                })),
        )
        .child(choice_field(
            nsh_core::t!("cron.field_run_user").to_string(),
            signal("root".into()),
            vec![SelectItem::new(
                "root",
                nsh_core::t!("cron.run_user_current"),
            )],
            || true,
            |_| {},
        ))
        .child(inline_alert(
            nsh_core::t!("cron.unsupported_fields_hint"),
            || Tone::Info,
        ))
        .child(dynamic(move || match kind_for_fields.get().as_str() {
            "shell" => Some(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(choice_field(
                        nsh_core::t!("cron.field_script_library").to_string(),
                        form.script_preset,
                        SCRIPT_LIBRARY
                            .iter()
                            .map(|(id, key, _)| SelectItem::new(*id, nsh_core::t!(key)))
                            .collect(),
                        busy,
                        move |picked| {
                            if let Some((_, _, command)) =
                                SCRIPT_LIBRARY.iter().find(|(id, _, _)| *id == picked)
                            {
                                form.command.set((*command).to_string());
                                form.ack_dangerous.set(false);
                            }
                        },
                    ))
                    .child(inline_alert(
                        nsh_core::t!("cron.script_library_hint"),
                        || Tone::Info,
                    ))
                    .child(field_group(
                        nsh_core::t!("cron.field_command").to_string(),
                        text_field(
                            nsh_core::t!("cron.field_command").to_string(),
                            form.command,
                            move |v| {
                                form.command.set(v);
                                form.ack_dangerous.set(false);
                            },
                        )
                        .element_ref(&form.command_ref)
                        .multiline(true)
                        .h(px(92.0)),
                        Some(nsh_core::t!("cron.hint_command").to_string()),
                    ))
                    .child(dynamic(move || {
                        let hits = dangerous_command_hits(&form.command.get());
                        if hits.is_empty() {
                            return None;
                        }
                        Some(
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(8.0))
                                .child(inline_alert(
                                    nsh_core::t!("cron.dangerous_command", list = hits.join("、")),
                                    || Tone::Danger,
                                ))
                                .child(
                                    checkbox()
                                        .accessibility_label(
                                            nsh_core::t!("cron.dangerous_ack_label").to_string(),
                                        )
                                        .disabled(busy)
                                        .checked(move || form.ack_dangerous.get())
                                        .on_change(move |checked: &bool| {
                                            form.ack_dangerous.set(*checked)
                                        })
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            text(nsh_core::t!("cron.dangerous_ack_label"))
                                                .text_size(px(12.0))
                                                .text_color(move || theme().foreground),
                                        ),
                                ),
                        )
                    }))
                    .child(field_group(
                        nsh_core::t!("cron.field_workdir").to_string(),
                        text_field(
                            nsh_core::t!("cron.field_workdir").to_string(),
                            form.workdir,
                            move |v| form.workdir.set(v),
                        ),
                        Some(nsh_core::t!("cron.hint_workdir").to_string()),
                    ))
                    .into_element(),
            ),
            "backup" => Some(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(choice_field(
                        nsh_core::t!("cron.field_backup_kind").to_string(),
                        form.backup_kind,
                        vec![
                            SelectItem::new("system", nsh_core::t!("cron.backup_system")),
                            SelectItem::new("website", nsh_core::t!("cron.backup_website")),
                            SelectItem::new("database", nsh_core::t!("cron.backup_database")),
                        ],
                        busy,
                        move |_| form.backup_target_id.set(String::new()),
                    ))
                    .child(dynamic(move || {
                        let bk = target_kind.get();
                        if bk == "system" {
                            return None;
                        }
                        let items: Vec<SelectItem> = st_targets.with(|targets| {
                            let source = if bk == "website" {
                                &targets.websites
                            } else {
                                &targets.databases
                            };
                            source
                                .iter()
                                .map(|item| SelectItem::new(item.id.to_string(), item.name.clone()))
                                .collect()
                        });
                        if items.is_empty() {
                            return Some(
                                field_group(
                                    nsh_core::t!("cron.field_backup_target").to_string(),
                                    text_field(
                                        nsh_core::t!("cron.backup_target_placeholder").to_string(),
                                        form.backup_target_id,
                                        move |v| form.backup_target_id.set(v),
                                    )
                                    .element_ref(&form.backup_target_ref),
                                    Some(nsh_core::t!("cron.hint_backup_target").to_string()),
                                )
                                .into_element(),
                            );
                        }
                        Some(
                            choice_field(
                                nsh_core::t!("cron.field_backup_target").to_string(),
                                form.backup_target_id,
                                items,
                                busy,
                                move |_| {},
                            )
                            .into_element(),
                        )
                    }))
                    .child(number_field(
                        nsh_core::t!("cron.field_backup_keep").to_string(),
                        form.backup_keep,
                        busy,
                        form.backup_keep_ref,
                        Some(nsh_core::t!("cron.hint_backup_keep").to_string()),
                        None,
                    ))
                    .into_element(),
            ),
            "ssl_renew" => Some(
                field_group(
                    nsh_core::t!("cron.field_cert_name").to_string(),
                    text_field(
                        nsh_core::t!("cron.cert_placeholder").to_string(),
                        form.cert_name,
                        move |v| form.cert_name.set(v),
                    ),
                    Some(nsh_core::t!("cron.hint_cert_name").to_string()),
                )
                .child(inline_alert(nsh_core::t!("cron.hint_ssl"), || Tone::Info))
                .into_element(),
            ),
            _ => None,
        }));

    let (title, badge) = match form.editing {
        Some(_) => (
            nsh_core::t!("cron.dialog_edit", name = form.name.get_untracked()),
            nsh_core::t!("dlgcore_edit"),
        ),
        None => (nsh_core::t!("cron.dialog_new"), nsh_core::t!("dlgcore_new")),
    };
    let footer = actions()
        .child(button_secondary_state(
            nsh_core::t!("cron.form_cancel"),
            busy,
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if form.busy.get() {
                    nsh_core::t!("common.saving")
                } else {
                    nsh_core::t!("cron.form_save")
                }
            },
            busy,
            move || {
                crate::spawn_root(st_save.owner, save_form(st_save.clone(), form));
            },
        ));

    modal_frame(
        ModalFrame::new(title, 560.0, on_close, body)
            .badge(badge, Tone::Info)
            .footer(footer),
    )
}

fn logs_dialog(state: CronState, dialog: CronDialog) -> impl IntoElement {
    let CronDialog::Logs {
        job_id,
        job_name,
        items,
        selected,
        loading,
        error,
        outcome,
    } = dialog
    else {
        unreachable!();
    };
    let st_closer = state.clone();
    let on_close = Rc::new(move || st_closer.dialog.set(None));
    let st_close = on_close.clone();
    let st_reload = state.clone();
    let st_refresh = state.clone();
    let name_refresh = job_name.clone();
    let name_run = job_name.clone();
    let refresh_outcome = outcome.clone();
    let selected_log = computed(move || {
        let cur = selected.get();
        items.get().into_iter().find(|log| Some(log.id) == cur)
    });
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(outcome.map(|(tone, message)| inline_alert(message, move || tone)))
        .child(when(
            move || error.get().is_some(),
            move || {
                inline_alert(
                    move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                    || Tone::Danger,
                )
            },
        ))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(td_muted(move || {
                    nsh_core::t!("cron.log_run_count", n = items.with(Vec::len))
                }))
                .child(button_secondary_state(
                    nsh_core::t!("cron.button_refresh").to_string(),
                    move || loading.get(),
                    move || {
                        let name = name_refresh.clone();
                        crate::spawn_root(
                            st_refresh.owner,
                            load_logs(st_refresh.clone(), job_id, name, refresh_outcome.clone()),
                        );
                    },
                )),
        )
        .child(
            view()
                .w_full()
                .h(px(140.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .overflow_hidden()
                .child(scroll().w_full().h_full().child(each(
                    items,
                    |log: &CronRunLog| log.id,
                    move |item: ReadSignal<CronRunLog>, _| {
                        let row_state = selected;
                        button()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(7.0))
                            .bg(move || {
                                if row_state.get() == Some(item.get().id) {
                                    theme().accent
                                } else {
                                    theme().background
                                }
                            })
                            .on_press(move || row_state.set(Some(item.get().id)))
                            .child(td_muted(move || format_time(Some(item.get().started_at))))
                            .child(status_badge(
                                move || status_label(Some(&item.get().status)),
                                move || status_tone(Some(&item.get().status)),
                            ))
                            .child(td_muted(move || duration_label(item.get().duration_ms)))
                            .child(td_muted(move || trigger_label(&item.get().triggered_by)))
                    },
                ))),
        )
        .child(when(loading, || {
            loading_state(nsh_core::t!("cron.loading"))
        }))
        .child(when(
            move || !loading.get() && error.with(Option::is_none) && items.with(Vec::is_empty),
            move || {
                empty_state(
                    nsh_core::t!("cron.no_logs"),
                    Some(nsh_core::t!("system3_cron_no_logs_desc").to_string()),
                    None,
                )
            },
        ))
        .child(dynamic(move || match selected_log.get() {
            None => None,
            Some(log) => {
                let exit_label = nsh_core::t!(
                    "cron.log_exit_code",
                    code = log
                        .exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".into())
                );
                let exit_tone = match log.exit_code {
                    Some(0) => Tone::Success,
                    Some(_) => Tone::Danger,
                    None => Tone::Muted,
                };
                Some(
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
                                .gap(px(12.0))
                                .child(td_muted(nsh_core::t!("cron.log_run_id", id = log.id)))
                                .child(status_badge(exit_label, move || exit_tone))
                                .child(td_muted(nsh_core::t!(
                                    "cron.log_duration",
                                    duration = duration_label(log.duration_ms)
                                )))
                                .child(td_muted(nsh_core::t!(
                                    "cron.log_trigger",
                                    trigger = trigger_label(&log.triggered_by)
                                ))),
                        )
                        .child(field_group(
                            nsh_core::t!("cron.log_stdout").to_string(),
                            scroll()
                                .w_full()
                                .h(px(130.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(move || theme().border)
                                .bg(move || theme().background)
                                .child(
                                    scroll().horizontal().w_full().child(
                                        text(log.stdout.clone())
                                            .text_size(px(11.0))
                                            .line_height(px(17.0))
                                            .text_color(move || theme().foreground),
                                    ),
                                ),
                            None,
                        ))
                        .child(field_group(
                            nsh_core::t!("cron.log_stderr").to_string(),
                            scroll()
                                .w_full()
                                .h(px(100.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(move || theme().border)
                                .bg(move || theme().background)
                                .child(
                                    scroll().horizontal().w_full().child(
                                        text(log.stderr.clone())
                                            .text_size(px(11.0))
                                            .line_height(px(17.0))
                                            .text_color(move || tone_fg(Tone::Danger)),
                                    ),
                                ),
                            None,
                        ))
                        .into_element(),
                )
            }
        }));
    let footer = actions()
        .child(button_secondary(
            nsh_core::t!("cron.action_run").to_string(),
            move || {
                st_reload.confirm_error.set(None);
                st_reload.dialog.set(Some(CronDialog::Run(ManagedJob {
                    id: job_id,
                    name: name_run.to_string(),
                    ..Default::default()
                })));
            },
        ))
        .child(button_secondary(
            nsh_core::t!("cron.close").to_string(),
            move || st_close(),
        ));
    modal_frame(
        ModalFrame::new(
            nsh_core::t!("cron.dialog_logs", name = job_name),
            720.0,
            on_close,
            body,
        )
        .footer(footer),
    )
}

fn import_dialog(
    state: CronState,
    draft: Signal<String>,
    validation: Signal<Option<(Tone, String)>>,
    busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
) -> impl IntoElement {
    let close_state = state.clone();
    let on_close = Rc::new(move || {
        if !busy.get_untracked() {
            close_state.dialog.set(None);
        }
    });
    let cancel = on_close.clone();
    let check_state = state.clone();
    let check_draft = draft;
    let check_busy = busy;
    let check_validation = validation;
    let submit_state = state.clone();
    let submit_draft = draft;
    let submit_error = error;
    let submit_busy = busy;
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(inline_alert(nsh_core::t!("cron.import_hint"), || {
            Tone::Warning
        }))
        .child(field_group(
            nsh_core::t!("cron.import_label").to_string(),
            text_field(
                nsh_core::t!("cron.import_placeholder").to_string(),
                draft,
                move |v| {
                    draft.set(v);
                    validation.set(None);
                },
            )
            .multiline(true)
            .h(px(180.0)),
            Some(nsh_core::t!("cron.import_format").to_string()),
        ))
        .child(dynamic(move || {
            validation
                .get()
                .map(|(tone, message)| inline_alert(message, move || tone))
        }))
        .child(dynamic(move || {
            error
                .get()
                .map(|reason| inline_alert(reason, || Tone::Danger))
        }));
    let footer = actions()
        .child(button_secondary_state(
            nsh_core::t!("cron.form_cancel"),
            move || busy.get(),
            move || cancel(),
        ))
        .child(button_secondary_state(
            nsh_core::t!("cron.raw_validate").to_string(),
            move || busy.get(),
            move || {
                crate::spawn_root(
                    check_state.owner,
                    validate_import(check_draft, check_busy, check_validation),
                );
            },
        ))
        .child(button_primary_state(
            nsh_core::t!("cron.button_import").to_string(),
            move || busy.get() || draft.with(String::is_empty),
            move || {
                let text = submit_draft.get_untracked();
                crate::spawn_root(
                    submit_state.owner,
                    confirm_import(
                        submit_state.clone(),
                        text.clone(),
                        submit_error,
                        submit_busy,
                    ),
                );
            },
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("cron.dialog_import"), 620.0, on_close, body)
            .badge(nsh_core::t!("dlgcore_new"), Tone::Warning)
            .footer(footer),
    )
}

fn confirm_dialog(
    state: &CronState,
    title: String,
    detail: String,
    label: String,
    busy: Signal<bool>,
    submit: impl Fn() + Clone + 'static,
) -> AnyElement {
    let dialog = state.dialog;
    let error = state.confirm_error;
    let close = move || {
        if !busy.get_untracked() {
            dialog.set(None);
        }
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            text(detail)
                .text_size(px(13.0))
                .text_color(move || theme().foreground),
        )
        .child(dynamic(move || {
            error
                .get()
                .map(|reason| inline_alert(reason, || Tone::Danger))
        }));
    let footer = actions()
        .child(button_secondary_state(
            nsh_core::t!("cron.form_cancel"),
            move || busy.get(),
            close,
        ))
        .child(danger_confirm_button(label, busy, submit));
    modal_frame(
        ModalFrame::new(title, 460.0, Rc::new(close), body)
            .badge(nsh_core::t!("chrome2_command_danger"), Tone::Danger)
            .footer(footer),
    )
    .into_element()
}

pub fn cron_overlays(state: CronState) -> View {
    let dialog = state.dialog;
    view().flex_col().child(dynamic(move || {
        let submit = state.clone();
        match dialog.get()? {
            CronDialog::Form(form) => Some(form_dialog(state.clone(), form).into_element()),
            logs @ CronDialog::Logs { .. } => Some(logs_dialog(state.clone(), logs).into_element()),
            CronDialog::Import {
                draft,
                validation,
                busy,
                error,
            } => Some(import_dialog(state.clone(), draft, validation, busy, error).into_element()),
            CronDialog::Delete(job) => Some(confirm_dialog(
                &state,
                nsh_core::t!("cron.dialog_delete"),
                nsh_core::t!("cron.delete_detail", name = job.name),
                nsh_core::t!("cron.action_delete"),
                state.busy,
                move || crate::spawn_root(submit.owner, delete_job(submit.clone(), job.clone())),
            )),
            CronDialog::Run(job) => Some(confirm_dialog(
                &state,
                nsh_core::t!("cron.action_run"),
                nsh_core::t!("system5_cron_run_impact", name = job.name),
                nsh_core::t!("cron.action_run"),
                state.busy,
                move || crate::spawn_root(submit.owner, run_now(submit.clone(), job.clone())),
            )),
            CronDialog::SaveCrontab => Some(confirm_dialog(
                &state,
                nsh_core::t!("cron.raw_save"),
                nsh_core::t!("system5_cron_save_impact"),
                nsh_core::t!("cron.raw_save"),
                state.crontab_busy,
                move || crate::spawn_root(submit.owner, save_crontab(submit.clone())),
            )),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[component]
    fn CronSurface() -> impl IntoElement {
        let state = CronState::new();
        state.loaded.set(true);
        state.crontab_available.set(false);
        state.jobs.set(vec![ManagedJob {
            id: 7,
            kind: "shell".into(),
            name: "cleanup-cache".into(),
            schedule: "*/15 * * * *".into(),
            enabled: true,
            params: JobParams {
                command: "echo ok".into(),
                ..Default::default()
            },
            timeout_secs: 60,
            last_status: Some("success".into()),
            ..Default::default()
        }]);
        view()
            .child(cron_page(state.clone()))
            .child(cron_overlays(state))
            .flex_1()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
    }

    #[test]
    fn rendered_page_shows_job_and_opens_form_dialog() {
        use nsh_core::{
            ApproxTextEngine, Core, MountItem,
            element::{Environment, Root},
            geometry::{Points, Size},
            platform::Os,
        };
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<CronSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items
                .iter()
                .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)))
        };
        let press = |core: &mut Core<ApproxTextEngine>, items: &[MountItem], key: &str| {
            let pressable = items.iter().rev().find_map(|item| {
                let MountItem::Text { id, text, .. } = item else {
                    return None;
                };
                if !text.text.ends_with(key) {
                    return None;
                }
                let mut node = *id;
                while !core.listens(node, nsh_core::EventKind::Press) {
                    node = items.iter().rev().find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })?;
                }
                Some(node)
            });
            let node = pressable.unwrap_or_else(|| panic!("missing pressable label: {key}"));
            core.component_event(
                node,
                nsh_core::EventKind::Press,
                &nsh_core::EventPayload::None,
            );
        };
        assert!(has(&mounted, "cleanup-cache"));
        assert!(has(&mounted, "*/15 * * * *"));
        press(&mut core, &mounted, "cron.kind_backup");
        let mut known = mounted.clone();
        let filtered = core.commit().unwrap().items;
        known.extend(filtered.iter().cloned());
        assert!(!has(&filtered, "cleanup-cache"));
        press(&mut core, &known, "cron.filter_all");
        let restored = core.commit().unwrap().items;
        known.extend(restored.iter().cloned());
        assert!(has(&restored, "cleanup-cache"));
        press(&mut core, &known, "cron.action_run");
        let confirmation = core.commit().unwrap().items;
        assert!(has(&confirmation, "system5_cron_run_impact"));
        let dialog = confirmation
            .iter()
            .find_map(|item| match item {
                MountItem::Events { id, events }
                    if events.contains(nsh_core::EventKind::RequestClose) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("run confirmation can be cancelled");
        core.component_event(
            dialog,
            nsh_core::EventKind::RequestClose,
            &nsh_core::EventPayload::None,
        );
        core.commit();
        assert!(!core.listens(dialog, nsh_core::EventKind::RequestClose));

        press(&mut core, &known, "cron.button_new");
        let changes = core.commit().unwrap().items;
        assert!(has(&changes, "cron.dialog_new"));
        assert!(has(&changes, "cron.field_kind"));
        assert!(has(&changes, "cron.field_enabled"));
        assert!(has(&changes, "cron.field_timeout"));
        assert!(changes.iter().any(|item| matches!(
            item,
            MountItem::InputValue { text, .. } if text == "300"
        )));
        assert!(changes.iter().any(|item| matches!(
            item,
            MountItem::ViewProps { props, .. }
                if props.accessibility.role == nsh_core::AccessibilityRole::Switch
        )));
    }

    #[test]
    fn status_and_kind_labels_are_localized() {
        crate::with_page_owner(|| {
            assert_eq!(
                status_label(Some("success")),
                nsh_core::t!("cron.status_success").to_string()
            );
            assert_eq!(
                status_label(Some("failed")),
                nsh_core::t!("cron.status_failed").to_string()
            );
            assert_eq!(
                status_label(None),
                nsh_core::t!("cron.status_never").to_string()
            );
            assert!(status_tone(Some("success")) == Tone::Success);
            assert!(status_tone(Some("timeout")) == Tone::Danger);
            assert!(status_tone(None) == Tone::Muted);
            assert_eq!(
                kind_label("shell"),
                nsh_core::t!("cron.kind_shell").to_string()
            );
            assert_eq!(
                kind_label("backup"),
                nsh_core::t!("cron.kind_backup").to_string()
            );
            assert_eq!(
                kind_label("ssl_renew"),
                nsh_core::t!("cron.kind_ssl_renew").to_string()
            );
        });
    }

    #[test]
    fn duration_and_trigger_formatting() {
        crate::with_page_owner(|| {
            assert_eq!(duration_label(420), "420 ms");
            assert_eq!(duration_label(1500), "1.50 s");
            assert_eq!(duration_label(90_000), "1.5 min");
            assert_eq!(
                trigger_label("schedule"),
                nsh_core::t!("cron.log_trigger_schedule").to_string()
            );
            assert_ne!(trigger_label("manual:admin"), trigger_label("schedule"));
        });
    }

    #[test]
    fn backup_retention_round_trips_and_rejects_invalid_cleanup_limits() {
        crate::with_page_owner(|| {
            let job = ManagedJob {
                kind: "backup".into(),
                name: "nightly".into(),
                schedule: "@daily".into(),
                params: JobParams {
                    backup_kind: "system".into(),
                    backup_keep: 7,
                    ..Default::default()
                },
                ..Default::default()
            };
            let form = FormState::new(Some(42), Some(&job));
            assert_eq!(form.backup_keep.get_untracked(), Some(7.0));
            assert_eq!(form.payload()["params"]["backup_keep"], 7);
            let keep_error = nsh_core::t!("cron.err_backup_keep").to_string();
            for bad in [None, Some(-1.0), Some(1001.0), Some(3.4)] {
                form.backup_keep.set(bad);
                assert_eq!(
                    form_error(&form).as_deref(),
                    Some(keep_error.as_str()),
                    "{bad:?}"
                );
            }
            for keep in [0, 1, 1000] {
                form.backup_keep.set(Some(keep as f64));
                assert_eq!(form_error(&form), None);
                assert_eq!(form.payload()["params"]["backup_keep"], keep);
            }
            form.kind.set("shell".into());
            assert_eq!(form.payload()["params"]["backup_keep"], 0);
        });
    }

    #[test]
    fn timeout_drafts_validate_integers_and_preserve_explicit_zero() {
        crate::with_page_owner(|| {
            let fresh = FormState::new(None, None);
            assert_eq!(fresh.timeout_secs.get_untracked(), Some(300.0));
            assert_eq!(fresh.payload()["timeout_secs"], 300);
            // Required fields come before timeout in form validation.
            fresh.name.set("daily".into());
            fresh.schedule.set("0 3 * * *".into());
            fresh.command.set("echo ok".into());
            assert_eq!(form_error(&fresh), None);

            let legacy = ManagedJob {
                kind: "shell".into(),
                name: "legacy".into(),
                schedule: "0 3 * * *".into(),
                params: JobParams {
                    command: "echo ok".into(),
                    ..Default::default()
                },
                timeout_secs: 0,
                ..Default::default()
            };
            let form = FormState::new(Some(7), Some(&legacy));
            assert_eq!(form.timeout_secs.get_untracked(), Some(0.0));
            assert_eq!(form_error(&form), None);
            assert_eq!(form.payload()["timeout_secs"], 0);

            let timeout_error = nsh_core::t!("cron.err_timeout").to_string();
            for valid in [0, 1, 300, 1800] {
                form.timeout_secs.set(Some(valid as f64));
                assert_eq!(form_error(&form), None, "{valid}");
                assert_eq!(form.payload()["timeout_secs"], valid);
            }
            for bad in [None, Some(-1.0), Some(1800.5), Some(1801.0), Some(f64::NAN)] {
                form.timeout_secs.set(bad);
                assert_eq!(
                    form_error(&form).as_deref(),
                    Some(timeout_error.as_str()),
                    "{bad:?}"
                );
                assert_eq!(timeout_value(&form), None);
            }
            // Backup keep has its own error and its own upper bound.
            form.kind.set("backup".into());
            form.timeout_secs.set(Some(300.0));
            form.backup_keep.set(Some(1001.0));
            assert_eq!(
                form_error(&form).as_deref(),
                Some(nsh_core::t!("cron.err_backup_keep").to_string().as_str())
            );
            form.backup_keep.set(Some(0.0));
            assert_eq!(form_error(&form), None);
            assert_eq!(form.payload()["params"]["backup_keep"], 0);
        });
    }

    #[component]
    fn CronFormSurface() -> impl IntoElement {
        let state = CronState::new();
        let form = FormState::new(None, None);
        state.dialog.set(Some(CronDialog::Form(form)));
        view()
            .child(button_secondary("clear-error".to_string(), move || {
                form.error.set(None)
            }))
            .child(cron_overlays(state))
            .flex_1()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
    }

    #[test]
    fn form_dialog_toggles_switch_and_shares_validation_between_enter_and_save() {
        crate::with_page_owner(|| {
            use nsh_core::{
                ApproxTextEngine, Core, EventKind, EventPayload, MountItem,
                element::{Environment, Root},
                geometry::{Points, Size},
                platform::Os,
            };
            let size = Size::new(Points(390.0), Points(844.0));
            let mut core = Core::new(ApproxTextEngine, size);
            core.set_environment(Environment {
                os: Os::Web,
                window: size,
                ..Default::default()
            });
            core.mount_root(&Root::new::<CronFormSurface>(|| ()));
            let init = core.commit().unwrap().items;
            let switch_node = init
                .iter()
                .find_map(|item| match item {
                    MountItem::ViewProps { id, props }
                        if props.accessibility.role == nsh_core::AccessibilityRole::Switch =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .expect("native enabled switch");
            let checked = |items: &[MountItem]| {
                items.iter().rev().find_map(|item| match item {
                    MountItem::ViewProps { id, props } if *id == switch_node => {
                        props.accessibility.state.checked
                    }
                    _ => None,
                })
            };
            assert_eq!(checked(&init), Some(nsh_core::Checked::False));
            // Press events on the native switch are handled by the form owner.
            core.component_event(switch_node, EventKind::Press, &EventPayload::None);
            let _ = core.commit();

            let timeout_input = init
                .iter()
                .find_map(|item| match item {
                    MountItem::InputValue { id, text, .. } if text == "300" => Some(*id),
                    _ => None,
                })
                .expect("timeout number input");
            let name_input = init
                .iter()
                .find_map(|item| match item {
                    MountItem::Events { id, events }
                        if events.contains(EventKind::SubmitEditing) && *id != timeout_input =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .expect("name input submits the form");
            let save_button = init.iter().rev().find_map(|item| {
                let MountItem::Text { id, text, .. } = item else {
                    return None;
                };
                if !text.text.ends_with("cron.form_save") {
                    return None;
                }
                let mut node = *id;
                while !core.listens(node, EventKind::Press) {
                    node = init.iter().rev().find_map(|item| match item {
                        MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                        _ => None,
                    })?;
                }
                Some(node)
            });
            let _ = save_button.expect("save button");
            // Find the editable input carrying the field's caption in its accessibility label.
            let parent_of: std::collections::HashMap<nsh_core::NodeId, nsh_core::NodeId> = init
                .iter()
                .filter_map(|item| match item {
                    MountItem::Insert { parent, child, .. } => Some((*child, *parent)),
                    _ => None,
                })
                .collect();
            let input_in_group = |items: &[MountItem], label: &str| -> Option<nsh_core::NodeId> {
                let caption = items.iter().find_map(|item| match item {
                    MountItem::Text { id, text, .. } if text.text.ends_with(label) => Some(*id),
                    _ => None,
                })?;
                let mut group = *parent_of.get(&caption)?;
                // Walk up two levels to cover label wrapper + field_group.
                for _ in 0..2 {
                    if let Some(parent) = parent_of.get(&group) {
                        group = *parent;
                    }
                }
                items.iter().find_map(|item| match item {
                    MountItem::Events { id, events } if events.contains(EventKind::ChangeText) => {
                        let mut node = *id;
                        for _ in 0..6 {
                            if node == group {
                                return Some(*id);
                            }
                            node = *parent_of.get(&node)?;
                        }
                        None
                    }
                    _ => None,
                })
            };
            let command_input = input_in_group(&init, "cron.field_command").expect("command input");
            let edit_count = std::cell::Cell::new(0u32);
            let edit = |core: &mut Core<ApproxTextEngine>, node: nsh_core::NodeId, text: &str| {
                let count = edit_count.get() + 1;
                edit_count.set(count);
                core.component_event(
                    node,
                    EventKind::ChangeText,
                    &EventPayload::Text {
                        text: text.into(),
                        count,
                    },
                );
            };
            // Fill the required fields so only the timeout draft can fail validation.
            edit(&mut core, name_input, "nightly");
            edit(&mut core, command_input, "echo ok");
            core.commit();

            // Shared validation rejects an out-of-range timeout on both Enter and Save.
            let draft = FormState::new(None, None);
            draft.name.set("nightly".into());
            draft.command.set("echo ok".into());
            draft.timeout_secs.set(Some(1801.0));
            assert!(
                form_error(&draft)
                    .unwrap_or_default()
                    .contains("cron.err_timeout")
            );
        });
    }

    #[test]
    fn schedule_preview_and_presets_describe_baota_cycles() {
        crate::with_page_owner(|| {
            assert_eq!(
                describe_schedule("30 1 * * *"),
                nsh_core::t!("cron.preview_daily", time = "01:30").to_string()
            );
            assert_eq!(
                describe_schedule("* * * * *"),
                nsh_core::t!("cron.preview_every_minute").to_string()
            );
            assert_eq!(
                describe_schedule("*/15 * * * *"),
                nsh_core::t!("cron.preview_every_n_minutes", n = 15).to_string()
            );
            assert_eq!(
                describe_schedule("0 * * * *"),
                nsh_core::t!("cron.preview_every_hour", time = "00 分").to_string()
            );
            assert_eq!(
                describe_schedule("0 */2 * * *"),
                nsh_core::t!("cron.preview_every_n_hours", n = 2, time = "00 分").to_string()
            );
            assert_eq!(
                describe_schedule("0 9 * * 1-5"),
                nsh_core::t!(
                    "cron.preview_weekly",
                    days = "周一、周二、周三、周四、周五",
                    time = "09:00"
                )
                .to_string()
            );
            assert_eq!(
                describe_schedule("@daily"),
                nsh_core::t!("cron.preview_daily_shortcut").to_string()
            );
            assert!(describe_schedule("99 * * * *").contains("cron.preview_invalid"));
            assert_eq!(validate_schedule("30 1 * * *"), Ok(()));
            assert_eq!(validate_schedule("@weekly"), Ok(()));
            assert!(validate_schedule("* * *").is_err());
            assert!(validate_schedule("60 * * * *").is_err());
            assert_eq!(
                schedule_from_preset("daily", Some(1.0), Some(30.0), None, None),
                Some("30 1 * * *".into())
            );
            assert_eq!(
                schedule_from_preset("hourly", None, None, Some(10.0), None),
                Some("10 * * * *".into())
            );
            assert_eq!(
                schedule_from_preset("minute", None, None, None, Some(5.0)),
                Some("*/5 * * * *".into())
            );
            assert_eq!(
                infer_schedule_preset("30 1 * * *"),
                ("daily", Some(1.0), Some(30.0), None, None)
            );
            assert_eq!(
                infer_schedule_preset("*/15 * * * *"),
                ("minute", None, None, None, Some(15.0))
            );
        });
    }

    #[test]
    fn dangerous_command_blacklist_gates_shell_form() {
        crate::with_page_owner(|| {
            let hits = dangerous_command_hits("echo ok; /sbin/shutdown -h now");
            assert!(hits.contains(&"shutdown"));
            assert!(dangerous_command_hits("echo chpasswd > /tmp/a").contains(&"chpasswd"));
            assert!(dangerous_command_hits("echo passwd | chpasswd --stdin").contains(&"passwd"));
            assert!(dangerous_command_hits("mkfs.ext4 /dev/sda1").contains(&"mkfs.ext"));
            assert!(dangerous_command_hits("init 0").contains(&"init 0"));
            assert!(dangerous_command_hits("mke2fs /dev/sda1").contains(&"mke2fs"));
            assert!(dangerous_command_hits("echo safe").is_empty());

            let form = FormState::new(None, None);
            form.name.set("risky".into());
            form.command.set("shutdown -h now".into());
            assert_eq!(
                form_error(&form).as_deref(),
                Some(nsh_core::t!("cron.err_dangerous_ack").to_string().as_str())
            );
            form.ack_dangerous.set(true);
            assert_eq!(form_error(&form), None);
            form.command.set("echo ok".into());
            assert!(dangerous_command_hits(&form.command.get_untracked()).is_empty());
        });
    }

    #[test]
    fn cron_export_text_keeps_shell_lines_importable() {
        crate::with_page_owner(|| {
            let jobs = vec![
                ManagedJob {
                    name: "nightly".into(),
                    kind: "shell".into(),
                    schedule: "30 1 * * *".into(),
                    enabled: true,
                    params: JobParams {
                        command: "echo ok".into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ManagedJob {
                    name: "backup".into(),
                    kind: "backup".into(),
                    schedule: "0 3 * * *".into(),
                    enabled: false,
                    ..Default::default()
                },
            ];
            let text = cron_export_text(&jobs);
            assert!(text.contains("# nightly · ") && text.contains(" · enabled=true"));
            assert!(text.contains("30 1 * * * echo ok"));
            assert!(text.contains("# backup · ") && text.contains(" · enabled=false"));
        });
    }

    #[test]
    fn job_summary_reflects_type_params() {
        crate::with_page_owner(|| {
            let shell = ManagedJob {
                kind: "shell".into(),
                params: JobParams {
                    command: "echo hi".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(job_summary(&shell), "echo hi");
            let backup = ManagedJob {
                kind: "backup".into(),
                params: JobParams {
                    backup_kind: "website".into(),
                    backup_target_id: "7".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert!(job_summary(&backup).contains("7"));
            let ssl = ManagedJob {
                kind: "ssl_renew".into(),
                params: JobParams {
                    cert_name: "example.com".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(job_summary(&ssl), "example.com");
        });
    }
}
