//! 计划任务页面（Page::Cron）与弹层：结构化 shell / 备份 / SSL 续签任务
//! 的新建编辑、启停、立即执行、执行日志查看，以及系统 Crontab 原文高级编辑。

use std::rc::Rc;

use nsh_base::{SelectItem, button, editor, select, theme};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::icons::{Icon, ui_icon};
use crate::pages::format_datetime_utc8;
use crate::ui::{
    ModalFrame, Tone, button_danger, button_primary, button_primary_state, button_secondary,
    button_secondary_state, card, field_group, filter_chip, icon_button, icon_button_danger,
    inline_alert, modal_frame, status_badge, text_field, tone_fg,
};
use crate::ui_layout::{
    SECTION_GAP, chip_group, empty_state, form_cell, form_grid, page_shell, table_head, table_row,
    td, td_mono, td_muted, text_tooltip, th,
};

const API: &str = "/api/v1/cron";
const BACKUP_KINDS: [&str; 3] = ["system", "website", "database"];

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

fn form_error(form: &FormState) -> Option<String> {
    let name = form.name.get_untracked();
    let schedule = form.schedule.get_untracked();
    let kind = form.kind.get_untracked();
    let timeout = form.timeout_secs.get_untracked();
    if name.trim().is_empty() {
        return Some(nsh_core::t!("cron.err_name").to_string());
    }
    if schedule.trim().is_empty() {
        return Some(nsh_core::t!("cron.err_schedule").to_string());
    }
    let timeout = timeout.trim().parse::<u32>().unwrap_or(0);
    if timeout > 1800 {
        return Some(nsh_core::t!("cron.err_timeout").to_string());
    }
    match kind.as_str() {
        "shell" => {
            if form.command.get_untracked().trim().is_empty() {
                return Some(nsh_core::t!("cron.err_command").to_string());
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
            if !matches!(
                form.backup_keep.get_untracked().trim().parse::<u32>(),
                Ok(0..=1000)
            ) {
                return Some(nsh_core::t!("cron.err_backup_keep").to_string());
            }
        }
        "ssl_renew" => {}
        _ => return Some(nsh_core::t!("cron.err_kind").to_string()),
    }
    None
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
    pub enabled: Signal<bool>,
    pub timeout_secs: Signal<String>,
    pub command: Signal<String>,
    pub workdir: Signal<String>,
    pub backup_kind: Signal<String>,
    pub backup_target_id: Signal<String>,
    pub backup_keep: Signal<String>,
    pub cert_name: Signal<String>,
    pub error: Signal<Option<SharedString>>,
    pub busy: Signal<bool>,
}

impl FormState {
    fn new(editing: Option<i64>, job: Option<&ManagedJob>) -> Self {
        let params = job.map(|j| j.params.clone()).unwrap_or_default();
        Self {
            editing,
            kind: signal(
                job.map(|j| j.kind.clone())
                    .unwrap_or_else(|| "shell".into()),
            ),
            name: signal(job.map(|j| j.name.clone()).unwrap_or_default()),
            schedule: signal(
                job.map(|j| j.schedule.clone())
                    .unwrap_or_else(|| "0 2 * * *".into()),
            ),
            enabled: signal(job.map(|j| j.enabled).unwrap_or(true)),
            timeout_secs: signal(
                job.map(|j| j.timeout_secs.to_string())
                    .unwrap_or_else(|| "300".into()),
            ),
            command: signal(params.command),
            workdir: signal(params.workdir),
            backup_kind: signal(if params.backup_kind.is_empty() {
                "system".into()
            } else {
                params.backup_kind
            }),
            backup_target_id: signal(params.backup_target_id),
            backup_keep: signal(params.backup_keep.to_string()),
            cert_name: signal(params.cert_name),
            error: signal(None),
            busy: signal(false),
        }
    }

    fn payload(&self) -> serde_json::Value {
        let kind = self.kind.get_untracked();
        json!({
            "name": self.name.get_untracked().trim(),
            "kind": kind,
            "schedule": self.schedule.get_untracked().trim(),
            "enabled": self.enabled.get_untracked(),
            "timeout_secs": self.timeout_secs.get_untracked().trim().parse::<u32>().unwrap_or(0),
            "params": {
                "command": if kind == "shell" { self.command.get_untracked().trim().to_string() } else { String::new() },
                "workdir": if kind == "shell" { self.workdir.get_untracked().trim().to_string() } else { String::new() },
                "backup_kind": if kind == "backup" { self.backup_kind.get_untracked() } else { String::new() },
                "backup_target_id": if kind == "backup" { self.backup_target_id.get_untracked().trim().to_string() } else { String::new() },
                "backup_keep": if kind == "backup" { self.backup_keep.get_untracked().trim().parse::<u32>().unwrap_or(0) } else { 0 },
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
    },
    Delete(ManagedJob),
}

pub struct CronInner {
    pub jobs: Signal<Vec<ManagedJob>>,
    pub loaded: Signal<bool>,
    pub busy: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub toast: Signal<Option<SharedString>>,
    pub filter: Signal<String>,
    pub dialog: Signal<Option<CronDialog>>,
    pub targets: Signal<Targets>,
    pub crontab_available: Signal<bool>,
    pub crontab_raw: Signal<String>,
    pub crontab_draft: Signal<String>,
    pub crontab_jobs: Signal<Vec<CrontabJob>>,
    pub crontab_note: Signal<Option<SharedString>>,
    pub crontab_editor: Signal<bool>,
    pub crontab_validation: Signal<Option<SharedString>>,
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
        Self {
            inner: Rc::new(CronInner {
                jobs: signal(Vec::new()),
                loaded: signal(false),
                busy: signal(false),
                error: signal(None),
                toast: signal(None),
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
        }
    }

    fn load_targets(self) {
        spawn(async move {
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
        let form = FormState::new(job.as_ref().map(|j| j.id), job.as_ref());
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
}

async fn load_logs(st: CronState, job_id: i64, job_name: SharedString) {
    let path = format!("{API}/jobs/{job_id}/logs");
    let dialog = CronDialog::Logs {
        job_id,
        job_name,
        items: signal(Vec::new()),
        selected: signal(None),
        loading: signal(true),
        error: signal(None),
    };
    st.dialog.set(Some(dialog));
    match crate::api_get_authed::<LogList>(&path).await {
        Ok(data) => {
            if let Some(CronDialog::Logs {
                items,
                selected,
                loading,
                ..
            }) = st.dialog.get_untracked()
            {
                let first = data.items.first().map(|l| l.id);
                items.set(data.items);
                selected.set(first);
                loading.set(false);
            }
        }
        Err(e) => {
            if let Some(CronDialog::Logs { loading, error, .. }) = st.dialog.get_untracked() {
                loading.set(false);
                error.set(Some(SharedString::from(e)));
            }
        }
    }
}

async fn toggle_job(st: CronState, job: ManagedJob) {
    st.busy.set(true);
    let path = format!("{API}/jobs/{}/toggle", job.id);
    let body = json!({"enabled": !job.enabled});
    let result = crate::api_post_authed::<ManagedJob>(&path, &body).await;
    st.busy.set(false);
    match result {
        Ok(_) => st
            .toast
            .set(Some(SharedString::from(nsh_core::t!("cron.toast_toggled")))),
        Err(e) => st.toast.set(Some(SharedString::from(format!(
            "{}: {e}",
            nsh_core::t!("cron.failed")
        )))),
    }
    load_cron(st).await;
}

async fn run_now(st: CronState, job: ManagedJob) {
    st.busy.set(true);
    let path = format!("{API}/jobs/{}/run", job.id);
    let result = crate::api_post_authed::<CronRunLog>(&path, &json!({})).await;
    st.busy.set(false);
    match result {
        Ok(log) => {
            let msg = if log.status == "success" {
                nsh_core::t!(
                    "cron.run_result_success",
                    name = job.name,
                    duration = duration_label(log.duration_ms)
                )
                .to_string()
            } else {
                let reason = if log.stderr.trim().is_empty() {
                    log.status.clone()
                } else {
                    log.stderr.trim().chars().take(160).collect()
                };
                nsh_core::t!("cron.run_result_failed", name = job.name, reason = reason).to_string()
            };
            st.toast.set(Some(SharedString::from(msg)));
        }
        Err(e) => st.toast.set(Some(SharedString::from(format!(
            "{}: {e}",
            nsh_core::t!("cron.failed")
        )))),
    }
    load_cron(st.clone()).await;
    let name = SharedString::from(job.name);
    load_logs(st, job.id, name).await;
}

async fn save_form(st: CronState, form: FormState) {
    if let Some(message) = form_error(&form) {
        form.error.set(Some(SharedString::from(message)));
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
                .set(Some(SharedString::from(nsh_core::t!("cron.toast_saved"))));
            load_cron(st).await;
        }
        Err(e) => form.error.set(Some(SharedString::from(e))),
    }
}

async fn delete_job(st: CronState, job: ManagedJob) {
    st.busy.set(true);
    let result = crate::api_delete_ok_authed(&format!("{API}/jobs/{}", job.id)).await;
    st.busy.set(false);
    st.dialog.set(None);
    match result {
        Ok(_) => st
            .toast
            .set(Some(SharedString::from(nsh_core::t!("cron.toast_deleted")))),
        Err(e) => st.toast.set(Some(SharedString::from(format!(
            "{}: {e}",
            nsh_core::t!("cron.failed")
        )))),
    }
    load_cron(st).await;
}

async fn validate_crontab(st: CronState) {
    let content = st.crontab_draft.get_untracked();
    match crate::api_post_authed::<CronValidateData>(
        &format!("{API}/validate"),
        &json!({"content": content}),
    )
    .await
    {
        Ok(data) => st.crontab_validation.set(validation_message(&data)),
        Err(e) => st.error.set(Some(SharedString::from(e))),
    }
}

async fn save_crontab(st: CronState) {
    let content = st.crontab_draft.get_untracked();
    st.crontab_busy.set(true);
    match crate::api_post_authed::<CronValidateData>(
        &format!("{API}/validate"),
        &json!({"content": content}),
    )
    .await
    {
        Ok(data) => match validation_message(&data) {
            Some(msg) => st.crontab_validation.set(Some(msg)),
            None => {
                st.crontab_validation.set(None);
                match crate::api_put_authed::<serde_json::Value>(
                    API,
                    &json!({"content": content, "confirm": true}),
                )
                .await
                {
                    Ok(_) => st
                        .toast
                        .set(Some(SharedString::from(nsh_core::t!("cron.raw_saved")))),
                    Err(e) => st.error.set(Some(SharedString::from(e))),
                }
                st.crontab_busy.set(false);
                load_cron(st).await;
                return;
            }
        },
        Err(e) => st.error.set(Some(SharedString::from(e))),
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
    let st_del = st.clone();
    let row_busy = st.busy;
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
            move || if enabled { Tone::Success } else { Tone::Muted },
        )))
        .child(
            view()
                .w(px(150.0))
                .flex_none()
                .flex_col()
                .gap(px(2.0))
                .child(
                    text(name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(move || theme().card_foreground)
                        .tooltip(text_tooltip(name.clone())),
                )
                .child(
                    text(summary.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(move || theme().muted_foreground)
                        .tooltip(text_tooltip(summary)),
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
                    move || row_busy.get(),
                    move || {
                        let st = st_run.clone();
                        spawn(run_now(st, action_job.clone()));
                    },
                ))
                .child(button_secondary_state(
                    nsh_core::t!("cron.action_logs").to_string(),
                    || false,
                    move || {
                        spawn(load_logs(
                            st_logs.clone(),
                            id,
                            SharedString::from(name.clone()),
                        ));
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
                    move || row_busy.get(),
                    move || {
                        spawn(toggle_job(st_toggle.clone(), toggle_job_data.clone()));
                    },
                ))
                .child(icon_button(
                    Icon::Pencil,
                    nsh_core::t!("cron.action_edit").to_string(),
                    || false,
                    || false,
                    move || {
                        st_form.clone().open_form(Some(edit_job.clone()));
                    },
                ))
                .child(icon_button_danger(
                    Icon::Trash2,
                    nsh_core::t!("cron.action_delete").to_string(),
                    || false,
                    move || {
                        st_del
                            .dialog
                            .set(Some(CronDialog::Delete(delete_job_data.clone())));
                    },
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
                                        move || if enabled { Tone::Success } else { Tone::Muted },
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
                                    .on_change(move |value: &SharedString| {
                                        draft.set(value.to_string());
                                        validation.set(None);
                                    }),
                            ),
                    )
                    .child(when(
                        move || validation.get().is_some(),
                        move || {
                            inline_alert(
                                move || validation.get().map(|v| v.to_string()).unwrap_or_default(),
                                || Tone::Warning,
                            )
                        },
                    ))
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
                                nsh_core::t!("cron.raw_validate").to_string(),
                                move || busy.get(),
                                move || {
                                    let s = CronState {
                                        inner: inner_check.clone(),
                                    };
                                    spawn(validate_crontab(s));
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
                                move || busy.get(),
                                move || {
                                    let s = CronState {
                                        inner: inner_save.clone(),
                                    };
                                    spawn(save_crontab(s));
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

pub fn cron_page(state: CronState) -> impl IntoElement {
    if !state.loaded.get_untracked() {
        spawn(load_cron(state.clone()));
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
    let toast = state.toast;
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
            .child(when(
                move || toast.get().is_some(),
                move || {
                    inline_alert(
                        move || toast.get().map(|t| t.to_string()).unwrap_or_default(),
                        || Tone::Success,
                    )
                },
            )),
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
    let st_targets = state.targets;
    let busy = move || form.busy.get();
    let kind = form.kind;
    let set_kind = move |next: String| {
        kind.set(next.clone());
        if next == "backup" && form.backup_kind.get_untracked().is_empty() {
            form.backup_kind.set("system".into());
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
        .child(form_grid().child(form_cell(field_group(
            nsh_core::t!("cron.field_name").to_string(),
            text_field(
                nsh_core::t!("cron.field_name").to_string(),
                form.name,
                move |v| {
                    form.name.set(v);
                },
            ),
            None,
        ))))
        .child(form_grid().child(form_cell(field_group(
            nsh_core::t!("cron.field_schedule").to_string(),
            text_field(
                nsh_core::t!("cron.field_schedule").to_string(),
                form.schedule,
                move |v| form.schedule.set(v),
            ),
            Some(nsh_core::t!("cron.hint_schedule").to_string()),
        ))))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(12.0))
                .child(filter_chip(
                    nsh_core::t!("cron.field_enabled").to_string(),
                    move || form.enabled.get(),
                    move || {
                        let cur = form.enabled.get_untracked();
                        form.enabled.set(!cur);
                    },
                ))
                .child(view().w(px(150.0)).child(field_group(
                    nsh_core::t!("cron.field_timeout").to_string(),
                    text_field(
                        nsh_core::t!("cron.field_timeout").to_string(),
                        form.timeout_secs,
                        move |v| form.timeout_secs.set(v),
                    ),
                    None,
                ))),
        )
        .child(dynamic(move || match kind_for_fields.get().as_str() {
            "shell" => Some(
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(field_group(
                        nsh_core::t!("cron.field_command").to_string(),
                        text_field(
                            nsh_core::t!("cron.field_command").to_string(),
                            form.command,
                            move |v| form.command.set(v),
                        ),
                        Some(nsh_core::t!("cron.hint_command").to_string()),
                    ))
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
                                    ),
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
                    .child(field_group(
                        nsh_core::t!("cron.field_backup_keep").to_string(),
                        text_field("0".to_string(), form.backup_keep, move |v| {
                            form.backup_keep.set(v)
                        }),
                        Some(nsh_core::t!("cron.hint_backup_keep").to_string()),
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

    let title = match form.editing {
        Some(_) => nsh_core::t!("cron.dialog_edit", name = form.name.get_untracked()),
        None => nsh_core::t!("cron.dialog_new"),
    };
    let footer = actions()
        .child(button_secondary(
            nsh_core::t!("cron.form_cancel").to_string(),
            move || cancel(),
        ))
        .child(button_primary_state(
            nsh_core::t!("cron.form_save").to_string(),
            busy,
            move || {
                spawn(save_form(st_save.clone(), form));
            },
        ));

    modal_frame(ModalFrame::new(title, 560.0, on_close, body).footer(footer))
}

fn logs_dialog(
    state: CronState,
    job_id: i64,
    job_name: SharedString,
    items: Signal<Vec<CronRunLog>>,
    selected: Signal<Option<i64>>,
    loading: Signal<bool>,
    error: Signal<Option<SharedString>>,
) -> impl IntoElement {
    let st_closer = state.clone();
    let on_close = Rc::new(move || st_closer.dialog.set(None));
    let st_close = on_close.clone();
    let st_reload = state.clone();
    let st_refresh = state.clone();
    let name_refresh = job_name.clone();
    let name_run = job_name.clone();
    let selected_log = computed(move || {
        let cur = selected.get();
        items.get().into_iter().find(|log| Some(log.id) == cur)
    });
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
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
                .child(td_muted(nsh_core::t!(
                    "cron.log_run_count",
                    n = items.get().len()
                )))
                .child(button_secondary_state(
                    nsh_core::t!("cron.button_refresh").to_string(),
                    move || loading.get(),
                    move || {
                        let name = name_refresh.clone();
                        spawn(load_logs(st_refresh.clone(), job_id, name));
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
        .child(when(
            move || loading.get(),
            move || td_muted(nsh_core::t!("cron.loading")),
        ))
        .child(when(
            move || !loading.get() && items.get().is_empty(),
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
                let s = st_reload.clone();
                spawn(run_now(
                    s,
                    ManagedJob {
                        id: job_id,
                        name: name_run.to_string(),
                        ..Default::default()
                    },
                ));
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

fn delete_dialog(state: CronState, job: ManagedJob) -> impl IntoElement {
    let st_closer = state.clone();
    let on_close = Rc::new(move || st_closer.dialog.set(None));
    let cancel = on_close.clone();
    let st_del = state.clone();
    let body = view().w_full().flex_col().gap(px(SECTION_GAP)).child(
        text(nsh_core::t!("cron.delete_detail", name = job.name.clone()))
            .max_w_full()
            .text_size(px(13.0))
            .line_height(px(20.0))
            .text_color(move || theme().foreground),
    );
    let footer = actions()
        .child(button_secondary(
            nsh_core::t!("cron.form_cancel").to_string(),
            move || cancel(),
        ))
        .child(button_danger(
            nsh_core::t!("cron.action_delete").to_string(),
            move || {
                spawn(delete_job(st_del.clone(), job.clone()));
            },
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("cron.dialog_delete"), 440.0, on_close, body).footer(footer),
    )
}

pub fn cron_overlays(state: CronState) -> View {
    let dialog = state.dialog;
    let toast = state.toast;
    let toast_box = when(
        move || toast.get().is_some(),
        move || {
            view().w_full().flex_row().justify_end().child(
                button()
                    .max_w(move || px(520.0_f32.min((window().width.0 - 32.0).max(200.0))))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(move || theme().card)
                    .border_1()
                    .border_color(move || theme().border)
                    .on_press(move || toast.set(None))
                    .child(
                        text(move || toast.get().map(|t| t.to_string()).unwrap_or_default())
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    ),
            )
        },
    );
    let dialog_box = dynamic(move || match dialog.get() {
        Some(CronDialog::Form(form)) => Some(form_dialog(state.clone(), form).into_element()),
        Some(CronDialog::Logs {
            job_id,
            job_name,
            items,
            selected,
            loading,
            error,
        }) => Some(
            logs_dialog(
                state.clone(),
                job_id,
                job_name,
                items,
                selected,
                loading,
                error,
            )
            .into_element(),
        ),
        Some(CronDialog::Delete(job)) => Some(delete_dialog(state.clone(), job).into_element()),
        None => None,
    });
    view().flex_col().child(toast_box).child(dialog_box)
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
        press(&mut core, &known, "cron.button_new");
        let changes = core.commit().unwrap().items;
        assert!(has(&changes, "cron.dialog_new"));
        assert!(has(&changes, "cron.field_kind"));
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
            assert_eq!(form.payload()["params"]["backup_keep"], 7);
            for bad in ["", "-1", "1001", "3.4"] {
                form.backup_keep.set(bad.into());
                assert!(form_error(&form).is_some(), "{bad}");
            }
            for keep in [0, 1, 1000] {
                form.backup_keep.set(keep.to_string());
                assert_eq!(form_error(&form), None);
                assert_eq!(form.payload()["params"]["backup_keep"], keep);
            }
            form.kind.set("shell".into());
            assert_eq!(form.payload()["params"]["backup_keep"], 0);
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
