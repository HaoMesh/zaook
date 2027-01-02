//! 备份与恢复中心：系统 / 网站 / 数据库备份的统一列表、创建、下载、删除与恢复确认。

use std::rc::Rc;

use nsh_base::{
    SelectItem, alert_dialog, tab, table, table_body, table_cell, table_head, table_header,
    table_row, tabs, theme, toggle, toggle_group,
};
use nsh_core::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::icons::Icon;
use crate::ui::choice_field;
use crate::ui::{
    ModalFrame, Tone, button_primary_state, button_secondary_state, card, field_group, icon_button,
    icon_button_danger, inline_alert, modal_frame, status_badge, text_field,
};
use crate::ui_layout::{
    SECTION_GAP, action_group, empty_state, error_state, form_cell, form_grid, loading_state,
    page_shell, table_panel, td, td_muted, th, toolbar,
};

use crate::website_ui::feedback::{copyable, danger_confirm, tip, with_tip};

mod drill;
mod targets;

const API: &str = "/api/v1/backups";
const KINDS: [&str; 3] = ["system", "website", "database"];

type Message = Signal<Option<SharedString>>;

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct BackupJob {
    id: i64,
    kind: String,
    target_id: String,
    name: String,
    filename: String,
    size_bytes: u64,
    status: String,
    created_at: i64,
    finished_at: Option<i64>,
    note: String,
    target_name: String,
    download_url: String,
}

#[derive(Deserialize)]
struct BackupList {
    items: Vec<BackupJob>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct BackupDetail {
    sha256: String,
    entries: Vec<ArchiveEntry>,
    key_fingerprint: Option<String>,
    key_compatible: Option<bool>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct ArchiveEntry {
    name: String,
    size_bytes: u64,
}

impl BackupDetail {
    fn can_restore(&self) -> bool {
        self.key_compatible != Some(false)
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct TargetItem {
    id: i64,
    name: String,
    #[serde(default)]
    driver: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Targets {
    websites: Vec<TargetItem>,
    databases: Vec<TargetItem>,
}

#[derive(Deserialize)]
struct DatabaseTargetList {
    #[serde(default)]
    items: Vec<TargetItem>,
}

#[derive(Clone, Copy, PartialEq)]
struct CreateForm {
    kind: Signal<String>,
    target_id: Signal<String>,
    name: Signal<String>,
    note: Signal<String>,
    error: Message,
}

impl CreateForm {
    fn new() -> Self {
        Self {
            kind: signal("system".into()),
            target_id: signal(String::new()),
            name: signal(String::new()),
            note: signal(String::new()),
            error: signal(None),
        }
    }

    fn payload(&self, targets: &Targets) -> Result<Value, String> {
        let kind = self.kind.get().trim().to_string();
        if !KINDS.contains(&kind.as_str()) {
            return Err(nsh_core::t!("backups.err_kind").to_string());
        }
        let target_id = self.target_id.get().trim().to_string();
        if kind == "system" {
            if !target_id.is_empty() {
                return Err(nsh_core::t!("backups.err_system_target").to_string());
            }
        } else {
            let id = target_id
                .parse::<i64>()
                .map_err(|_| nsh_core::t!("backups.err_target_required").to_string())?;
            let exists = if kind == "website" {
                targets.websites.iter().any(|item| item.id == id)
            } else {
                targets.databases.iter().any(|item| item.id == id)
            };
            if !exists {
                return Err(nsh_core::t!("backups.err_target_required").to_string());
            }
        }
        let name = self.name.get().trim().to_string();
        if !name.is_empty() && !valid_name(&name) {
            return Err(nsh_core::t!("backups.err_name").to_string());
        }
        let note: String = self.note.get().trim().chars().take(200).collect();
        let mut body = json!({ "kind": kind, "note": note });
        if !name.is_empty() {
            body["name"] = json!(name);
        }
        if !target_id.is_empty() {
            body["target_id"] = json!(target_id);
        }
        Ok(body)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Backups,
    Targets,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Create(CreateForm),
    Drills {
        selected: Option<i64>,
        history: Rc<drill::History>,
    },
    Report(Rc<drill::Report>),
    Inspect {
        job: BackupJob,
        detail: Rc<BackupDetail>,
        restore: bool,
    },
    TargetForm(targets::TargetForm),
    RemoteObjects {
        target: targets::RemoteTarget,
        objects: Rc<Vec<targets::RemoteObject>>,
    },
    RemoteUpload {
        job: BackupJob,
        target_id: Signal<String>,
        error: Message,
    },
}

#[derive(Clone, Copy)]
struct BackupState {
    tab: Signal<Tab>,
    items: Signal<Vec<BackupJob>>,
    remote_targets: Signal<Vec<targets::RemoteTarget>>,
    remote_loading: Signal<bool>,
    remote_error: Message,
    targets: Signal<Targets>,
    targets_loading: Signal<bool>,
    website_target_error: Message,
    database_target_error: Message,
    filter: Signal<String>,
    loading: Signal<bool>,
    busy: Signal<bool>,
    error: Message,
    notice: Message,
    dialog: Signal<Option<Dialog>>,
    dialog_error: Message,
    dialog_notice: Message,
    owner: Owner,
    confirm: Signal<Option<DialogCloser>>,
    confirm_seq: Signal<u64>,
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn read_only() -> bool {
    crate::auth_signals().is_some_and(|auth| {
        auth.permissions.with(|permissions| {
            !permissions
                .iter()
                .any(|p| p == "*" || p == "backups.manage")
        })
    })
}

pub(super) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(super) fn format_time(secs: i64) -> String {
    if secs <= 0 {
        return nsh_core::t!("common.unknown").to_string();
    }
    crate::pages::format_datetime_utc8((secs as u64).saturating_mul(1000))
}

fn kind_label(kind: &str) -> String {
    match kind {
        "system" => nsh_core::t!("backups.kind_system").to_string(),
        "website" => nsh_core::t!("backups.kind_website").to_string(),
        "database" => nsh_core::t!("backups.kind_database").to_string(),
        "" => nsh_core::t!("common.unknown"),
        other => other.to_string(),
    }
}

fn kind_badge(kind: &str) -> View {
    let tone = if KINDS.contains(&kind) {
        Tone::Info
    } else {
        Tone::Muted
    };
    status_badge(kind_label(kind), move || tone)
}

fn status_tone(status: &str) -> Tone {
    match status {
        "completed" | "running" => Tone::Success,
        "failed" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn status_label(status: &str) -> String {
    match status {
        "completed" => nsh_core::t!("backups.status_completed").to_string(),
        "running" => nsh_core::t!("backups.status_running").to_string(),
        "failed" => nsh_core::t!("backups.status_failed").to_string(),
        "" => nsh_core::t!("common.unknown"),
        other => other.to_string(),
    }
}

impl BackupState {
    fn new() -> Self {
        let state = Self {
            owner: Owner::current(),
            tab: signal(Tab::Backups),
            items: signal(Vec::new()),
            remote_targets: signal(Vec::new()),
            remote_loading: signal(false),
            remote_error: signal(None),
            targets: signal(Targets::default()),
            targets_loading: signal(false),
            website_target_error: signal(None),
            database_target_error: signal(None),
            filter: signal(String::new()),
            loading: signal(false),
            busy: signal(false),
            error: signal(None),
            notice: signal(None),
            dialog: signal(None),
            dialog_error: signal(None),
            dialog_notice: signal(None),
            confirm: signal_with(None, SignalEquals::Never),
            confirm_seq: signal(0),
        };
        // 离开页面时收起原生确认框，之后到达的答复不再生效。
        state.owner.run(|| cleanup(move || state.drop_confirm()));
        state
    }

    fn drop_confirm(self) {
        if let Some(closer) = self.confirm.get_untracked() {
            self.confirm.set(None);
            self.confirm_seq.set(self.confirm_seq.get_untracked() + 1);
            closer.close();
        }
    }

    fn load_remote_targets(self) {
        if self.remote_loading.get_untracked() {
            return;
        }
        self.remote_loading.set(true);
        self.remote_error.set(None);
        spawn(async move {
            match targets::fetch_targets().await {
                Ok(list) => self.remote_targets.set(list),
                Err(e) => self.remote_error.set(Some(e.into())),
            }
            self.remote_loading.set(false);
        });
    }

    fn load(self) {
        if self.loading.get_untracked() {
            return;
        }
        self.loading.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<BackupList>(API).await {
                Ok(data) => self.items.set(data.items),
                Err(e) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }

    fn load_targets(self) {
        if self.targets_loading.get_untracked() {
            return;
        }
        self.targets_loading.set(true);
        self.website_target_error.set(None);
        self.database_target_error.set(None);
        spawn(async move {
            match crate::api_get_authed::<crate::website_ui::WebsiteListData>("/api/v1/websites")
                .await
            {
                Ok(data) => self.targets.update(|targets| {
                    targets.websites = data
                        .items
                        .into_iter()
                        .map(|site| TargetItem {
                            id: site.id,
                            name: site.name,
                            driver: String::new(),
                        })
                        .collect();
                }),
                Err(e) => self.website_target_error.set(Some(e.into())),
            }
            match crate::api_get_authed::<DatabaseTargetList>("/api/v1/databases").await {
                Ok(data) => self
                    .targets
                    .update(|targets| targets.databases = data.items),
                Err(e) => self.database_target_error.set(Some(e.into())),
            }
            self.targets_loading.set(false);
        });
    }

    fn open(self, dialog: Dialog) {
        self.dialog_error.set(None);
        self.dialog_notice.set(None);
        self.dialog.set(Some(dialog));
    }

    fn create(self, form: CreateForm) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        let target_error = form.kind.with_untracked(|kind| match kind.as_str() {
            "website" => self.website_target_error.get_untracked(),
            "database" => self.database_target_error.get_untracked(),
            _ => None,
        });
        if let Some(error) = target_error {
            form.error.set(Some(error));
            return;
        }
        if self.targets_loading.get_untracked() && form.kind.with_untracked(|kind| kind != "system")
        {
            return;
        }
        let payload = match self.targets.with_untracked(|targets| form.payload(targets)) {
            Ok(value) => value,
            Err(e) => {
                form.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        form.error.set(None);
        spawn(async move {
            match crate::api_post_authed::<BackupJob>(API, &payload).await {
                Ok(job) => {
                    self.dialog.set(None);
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "backups.created",
                        name = job.name.clone()
                    ))));
                    self.load();
                }
                Err(e) => form.error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }

    fn remove(self, job: BackupJob) {
        if self.busy.get_untracked() || read_only() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_delete_ok_authed(&format!("{API}/{}", job.id)).await {
                Ok(()) => {
                    self.notice.set(Some(SharedString::from(nsh_core::t!(
                        "backups.deleted",
                        name = job.name.clone()
                    ))));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }

    fn inspect(self, job: BackupJob, restore: bool) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        spawn(async move {
            match crate::api_get_authed::<BackupDetail>(&format!("{API}/{}", job.id)).await {
                Ok(detail) => self.open(Dialog::Inspect {
                    job,
                    detail: Rc::new(detail),
                    restore,
                }),
                Err(err) => self.error.set(Some(err.into())),
            }
            self.busy.set(false);
        });
    }

    fn restore(self, job_id: i64, detail: &BackupDetail, ack: Signal<bool>) {
        if !ack.get_untracked() || !detail.can_restore() || self.busy.get_untracked() || read_only()
        {
            return;
        }
        self.busy.set(true);
        self.dialog_error.set(None);
        // Send only the digest actually reviewed. Never refresh it after the user's confirmation.
        let body = json!({ "confirm": true, "digest": detail.sha256 });
        spawn(async move {
            match crate::api_post_ok_authed(&format!("{API}/{job_id}/restore"), &body).await {
                Ok(()) => {
                    self.dialog.set(None);
                    self.notice
                        .set(Some(SharedString::from(nsh_core::t!("backups.restored"))));
                    self.load();
                }
                Err(e) => self.dialog_error.set(Some(e.into())),
            }
            self.busy.set(false);
        });
    }
}

pub fn backup_page() -> impl IntoElement {
    let state = BackupState::new();
    state.load();
    state.load_targets();
    state.load_remote_targets();
    page_view(state)
}

fn page_view(state: BackupState) -> View {
    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(body_view(state)))
        .child(dynamic(move || {
            state.dialog.get().map(|dialog| match dialog {
                Dialog::Create(form) => create_modal(state, form).into_element(),
                Dialog::Drills { selected, history } => {
                    drill::modal(state, selected, history).into_element()
                }
                Dialog::Report(report) => drill::report_modal(state, report).into_element(),
                Dialog::Inspect {
                    job,
                    detail,
                    restore,
                } => inspect_modal(state, job, detail, restore).into_element(),
                Dialog::TargetForm(form) => targets::form_modal(state, form).into_element(),
                Dialog::RemoteObjects { target, objects } => {
                    targets::objects_modal(state, target, objects).into_element()
                }
                Dialog::RemoteUpload {
                    job,
                    target_id,
                    error,
                } => targets::upload_modal(state, job, target_id, error).into_element(),
            })
        }))
}

fn alerts(error: Message, notice: Message) -> impl IntoElement {
    crate::command_ui::bridge_plain(notice, crate::ui::Tone::Success);
    dynamic(move || {
        if let Some(e) = error.get() {
            Some(error_state(e))
        } else {
            notice.get().map(|msg| inline_alert(msg, || Tone::Success))
        }
    })
}

/// 原生 tab：选中态、键盘行为与读屏语义都由 `tab()` / `tabs()` 提供。
fn view_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::TabElement {
    tab()
        .selected(selected)
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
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
        .hover(|s| s.opacity(0.9))
        .child(
            text(label)
                .text_size(px(11.5))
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

fn body_view(state: BackupState) -> View {
    let disabled = move || state.loading.get() || state.busy.get() || read_only();
    let tab_bar = tabs()
        .orientation(Some(nsh_core::geometry::Axis::Horizontal))
        .accessibility_label(nsh_core::t!("backups.tabs_label"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(view_tab(
            nsh_core::t!("backups.tab_backups").to_string(),
            move || state.tab.get() == Tab::Backups,
            move || state.tab.set(Tab::Backups),
        ))
        .child(view_tab(
            nsh_core::t!("backups.tab_targets").to_string(),
            move || state.tab.get() == Tab::Targets,
            move || {
                state.tab.set(Tab::Targets);
                state.load_remote_targets();
            },
        ));
    let chips: [(&'static str, &'static str); 4] = [
        ("", "backups.filter_all"),
        ("system", "backups.kind_system"),
        ("website", "backups.kind_website"),
        ("database", "backups.kind_database"),
    ];
    let filter_bar = dynamic(move || {
        let items = state.items.get();
        let counts = chips.map(|(value, _)| {
            if value.is_empty() {
                items.len()
            } else {
                items.iter().filter(|job| job.kind == value).count()
            }
        });
        toggle_group()
            .axis(nsh_core::geometry::Axis::Horizontal)
            .accessibility_label(nsh_core::t!("backups.field_kind"))
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(6.0))
            .children(chips.into_iter().zip(counts).map(|((value, key), count)| {
                let target = state;
                let active_value = value;
                let label = format!("{} ({count})", nsh_core::t!(key));
                let active = move || target.filter.get().as_str() == active_value;
                toggle()
                    .pressed(active)
                    .accessibility_label(label.clone())
                    .h(px(26.0))
                    .px(px(10.0))
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(move || {
                        if active() {
                            theme().primary
                        } else {
                            theme().border
                        }
                    })
                    .bg(move || {
                        if active() {
                            theme().primary
                        } else {
                            theme().background
                        }
                    })
                    .on_change(move |_: &bool| target.filter.set(active_value.into()))
                    .child(
                        text(label)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || {
                                if active() {
                                    theme().primary_foreground
                                } else {
                                    theme().foreground
                                }
                            }),
                    )
                    .into_element()
            }))
    });

    let table = dynamic(move || {
        let filter = state.filter.get();
        state.items.with(|items| {
            if items.is_empty() {
                if state.loading.get() {
                    return table_panel()
                        .child(loading_state(nsh_core::t!("infra3_backups_loading")));
                }
                if state.error.with(Option::is_some) {
                    return view();
                }
                return table_panel().child(empty_state(
                    nsh_core::t!("infra3_backup_empty_title"),
                    Some(nsh_core::t!("backups.empty_desc")),
                    Some(
                        button_primary_state(nsh_core::t!("backups.create"), disabled, move || {
                            state.dialog.set(Some(Dialog::Create(CreateForm::new())));
                        })
                        .into_element(),
                    ),
                ));
            }
            let mut rows = items
                .iter()
                .filter(|job| filter.is_empty() || job.kind == filter)
                .peekable();
            if rows.peek().is_none() {
                return table_panel().child(empty_state(
                    nsh_core::t!("infra3_backup_filter_empty_title"),
                    Some(nsh_core::t!("infra3_backup_filter_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("infra3_backup_filter_clear"),
                            || false,
                            move || state.filter.set(String::new()),
                        )
                        .into_element(),
                    ),
                ));
            }
            let header = table_header().w_full().min_w(px(0.0)).flex_col().child(
                table_row()
                    .w_full()
                    .min_w(px(0.0))
                    .h(px(34.0))
                    .flex_none()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().background)
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(nsh_core::t!("backups.th_name"))),
                    )
                    .child(
                        table_head()
                            .w(px(96.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_kind"))),
                    )
                    .child(
                        table_head()
                            .w(px(150.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_target"))),
                    )
                    .child(
                        table_head()
                            .w(px(88.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_size"))),
                    )
                    .child(
                        table_head()
                            .w(px(148.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_created"))),
                    )
                    .child(
                        table_head()
                            .w(px(76.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_status"))),
                    )
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(nsh_core::t!("backups.th_note"))),
                    )
                    .child(
                        table_head()
                            .w(px(272.0))
                            .flex_none()
                            .justify_end()
                            .child(th(nsh_core::t!("backups.th_actions"))),
                    ),
            );
            view().w_full().min_w(px(0.0)).child(
                scroll().horizontal().w_full().min_w(px(0.0)).child(
                    table()
                        .w_full()
                        .min_w(px(1028.0))
                        .flex_col()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().card)
                        .overflow_hidden()
                        .accessibility_label(nsh_core::t!("backups.table_label"))
                        .child(header)
                        .child(
                            table_body()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_col()
                                .children(rows.cloned().map(|job| backup_row(state, job))),
                        ),
                ),
            )
        })
    });

    let local_content = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            filter_bar,
            action_group()
                .child(button_secondary_state(
                    move || {
                        if state.loading.get() {
                            nsh_core::t!("infra3_backups_loading")
                        } else {
                            nsh_core::t!("common.refresh")
                        }
                    },
                    move || state.loading.get() || state.busy.get(),
                    move || state.load(),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("infra3_backup_drill_button"),
                    move || state.busy.get(),
                    move || drill::open(state, None),
                ))
                .child(button_primary_state(
                    nsh_core::t!("backups.create"),
                    disabled,
                    move || state.dialog.set(Some(Dialog::Create(CreateForm::new()))),
                )),
        ))
        .child(alerts(state.error, state.notice))
        .child(
            card()
                .child(dynamic(move || {
                    let (total, completed, running, failed) = state.items.with(|items| {
                        items.iter().fold(
                            (items.len(), 0usize, 0usize, 0usize),
                            |(total, completed, running, failed), job| match job.status.as_str() {
                                "completed" => (total, completed + 1, running, failed),
                                "running" => (total, completed, running + 1, failed),
                                "failed" => (total, completed, running, failed + 1),
                                _ => (total, completed, running, failed),
                            },
                        )
                    });
                    action_group()
                        .child(status_badge(
                            nsh_core::t!("backups.summary", total = total),
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            format!("{} {completed}", nsh_core::t!("backups.status_completed")),
                            move || {
                                if completed > 0 {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            format!("{} {running}", nsh_core::t!("backups.status_running")),
                            move || {
                                if running > 0 {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            format!("{} {failed}", nsh_core::t!("backups.status_failed")),
                            move || {
                                if failed > 0 {
                                    Tone::Danger
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                }))
                .child(
                    text(SharedString::from(nsh_core::t!("backups.note_hint")))
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(table);

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            tab_bar,
            dynamic(move || {
                (state.tab.get() == Tab::Targets).then(|| {
                    action_group()
                        .child(button_secondary_state(
                            move || {
                                if state.remote_loading.get() {
                                    nsh_core::t!("infra3_targets_loading")
                                } else {
                                    nsh_core::t!("common.refresh")
                                }
                            },
                            move || state.remote_loading.get() || state.busy.get(),
                            move || state.load_remote_targets(),
                        ))
                        .child(button_primary_state(
                            nsh_core::t!("backups.target_create"),
                            move || state.remote_loading.get() || state.busy.get() || read_only(),
                            move || {
                                state.dialog.set(Some(Dialog::TargetForm(
                                    targets::TargetForm::new_create(),
                                )))
                            },
                        ))
                })
            }),
        ))
        .child(when(
            move || state.busy.get() && state.dialog.with(Option::is_none),
            || loading_state(nsh_core::t!("infra4_processing")),
        ))
        .child(dynamic(move || {
            if state.tab.get() == Tab::Targets {
                targets::targets_view(state).into_element()
            } else {
                local_content.clone().into_element()
            }
        }))
}

fn backup_row(state: BackupState, job: BackupJob) -> impl IntoElement {
    let id = job.id;
    let name = job.name.clone();
    let filename = job.filename.clone();
    let download_url = format!("{}{API}/{id}/download", crate::api_base());
    let kind = kind_badge(&job.kind);
    let target = if job.target_name.is_empty() {
        job.target_id.clone()
    } else {
        format!("{} (#{})", job.target_name, job.target_id)
    };
    let size = format_size(job.size_bytes);
    let created = format_time(job.created_at);
    let tone = status_tone(&job.status);
    let status = status_badge(status_label(&job.status), move || tone);
    let note = job.note.clone();
    let detail_job = job.clone();
    let upload_job = job.clone();
    let restore_job = job.clone();
    let delete_job = job.clone();
    let busy = move || state.loading.get() || state.busy.get();
    let disabled = move || busy() || read_only();

    table_row()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(2.0))
                .child(with_tip(td(name.clone()), name))
                .child(copyable(
                    td_muted(filename.clone()),
                    nsh_core::t!("infra5_backup_filename"),
                    filename,
                )),
        )
        .child(table_cell().w(px(96.0)).flex_none().child(kind))
        .child(
            table_cell()
                .w(px(150.0))
                .flex_none()
                .child(with_tip(td_muted(target.clone()), target)),
        )
        .child(table_cell().w(px(88.0)).flex_none().child(td(size)))
        .child(
            table_cell()
                .w(px(148.0))
                .flex_none()
                .child(td_muted(created)),
        )
        .child(table_cell().w(px(76.0)).flex_none().child(status))
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td_muted(note.clone()), note)),
        )
        .child(
            table_cell().w(px(272.0)).flex_none().child(
                action_group()
                    .w_full()
                    .justify_end()
                    .child(
                        icon_button(
                            Icon::List,
                            nsh_core::t!("backups.details"),
                            || false,
                            busy,
                            move || state.inspect(detail_job.clone(), false),
                        )
                        .disabled(busy)
                        .tooltip(tip(nsh_core::t!("backups.details"))),
                    )
                    .child(
                        icon_button(
                            Icon::Download,
                            nsh_core::t!("backups.download"),
                            || false,
                            disabled,
                            move || download(&download_url, state.error, state.notice),
                        )
                        .disabled(disabled)
                        .tooltip(tip(nsh_core::t!("backups.download"))),
                    )
                    .child(
                        icon_button(
                            Icon::Upload,
                            nsh_core::t!("backups.upload_action"),
                            || false,
                            disabled,
                            move || targets::open_upload(state, upload_job.clone()),
                        )
                        .disabled(disabled)
                        .tooltip(tip(nsh_core::t!("backups.upload_action"))),
                    )
                    .child(button_secondary_state(
                        nsh_core::t!("infra3_backup_drill_action"),
                        busy,
                        move || drill::open(state, Some(id)),
                    ))
                    .child(button_secondary_state(
                        nsh_core::t!("backups.restore"),
                        disabled,
                        move || state.inspect(restore_job.clone(), true),
                    ))
                    .child(
                        icon_button_danger(
                            Icon::Trash2,
                            nsh_core::t!("backups.delete"),
                            disabled,
                            move || confirm_delete(state, delete_job.clone()),
                        )
                        .disabled(disabled)
                        .tooltip(tip(nsh_core::t!("backups.delete"))),
                    ),
            ),
        )
}

fn download(url: &str, error: Message, notice: Message) {
    let request = nsh_core::element::open_url(url.to_owned());
    error.set(None);
    notice.set(None);
    spawn(async move {
        if request.await {
            notice.set(Some(nsh_core::t!("infra5_download_opened").into()));
        } else {
            error.set(Some(nsh_core::t!("infra5_download_failed").into()));
        }
    });
}

fn close_handler(state: BackupState) -> Rc<dyn Fn()> {
    Rc::new(move || {
        if !state.busy.get_untracked() {
            state.dialog.set(None);
        }
    })
}

fn create_modal(state: BackupState, form: CreateForm) -> impl IntoElement {
    let on_close = close_handler(state);
    let cancel = on_close.clone();
    let busy = move || state.busy.get();
    let kind_items = vec![
        SelectItem::new("system", nsh_core::t!("backups.kind_system")),
        SelectItem::new("website", nsh_core::t!("backups.kind_website")),
        SelectItem::new("database", nsh_core::t!("backups.kind_database")),
    ];
    let target_kind = form.kind;
    let kind_for_hint = form.kind;
    let target_state = state;
    let reset_target = move |_| form.target_id.set(String::new());
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || form.error.get().map(error_state)))
        .child(form_grid().child(form_cell(choice_field(
            nsh_core::t!("backups.field_kind"),
            form.kind,
            kind_items,
            busy,
            reset_target,
        ))))
        .child(dynamic(move || {
            let kind = target_kind.get();
            if kind == "system" {
                return None;
            }
            if target_state.targets_loading.get() {
                return Some(loading_state(nsh_core::t!("infra5_backup_target_lookup")));
            }
            let load_error = if kind == "website" {
                target_state.website_target_error
            } else {
                target_state.database_target_error
            };
            if let Some(error) = load_error.get() {
                return Some(
                    view()
                        .flex_col()
                        .items_start()
                        .gap(px(8.0))
                        .child(error_state(error))
                        .child(button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            busy,
                            move || target_state.load_targets(),
                        )),
                );
            }
            let items: Vec<SelectItem> = target_state.targets.with(|targets| {
                let source = if kind == "website" {
                    &targets.websites
                } else {
                    &targets.databases
                };
                source
                    .iter()
                    .map(|item| {
                        SelectItem::new(
                            item.id.to_string(),
                            if kind == "database" && !item.driver.is_empty() {
                                format!("{} ({})", item.name, item.driver)
                            } else {
                                item.name.clone()
                            },
                        )
                    })
                    .collect()
            });
            let missing = items.is_empty();
            let select = form_grid().child(form_cell(choice_field(
                nsh_core::t!("backups.field_target"),
                form.target_id,
                items,
                busy,
                |_| {},
            )));
            Some(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(8.0))
                    .child(if missing {
                        empty_state(
                            nsh_core::t!("infra3_backup_targets_none_kind"),
                            None,
                            Some(
                                button_secondary_state(
                                    nsh_core::t!("common.refresh"),
                                    busy,
                                    move || target_state.load_targets(),
                                )
                                .into_element(),
                            ),
                        )
                    } else {
                        select
                    }),
            )
        }))
        .child(
            form_grid().child(form_cell(field_group(
                nsh_core::t!("backups.field_name"),
                text_field(
                    nsh_core::t!("backups.field_name_hint"),
                    form.name,
                    move |v| form.name.set(v),
                )
                .readonly(busy)
                .on_submit(move |_: &str| state.create(form)),
                Some(nsh_core::t!("backups.field_name_help")),
            ))),
        )
        .child(form_grid().child(form_cell(field_group(
            nsh_core::t!("backups.field_note"),
            text_field(
                nsh_core::t!("backups.field_note_hint"),
                form.note,
                move |v| form.note.set(v),
            ),
            None,
        ))))
        .child(
            text(move || match kind_for_hint.get().as_str() {
                "website" => nsh_core::t!("backups.website_hint"),
                "database" => nsh_core::t!("backups.database_hint"),
                _ => nsh_core::t!("backups.system_hint"),
            })
            .text_size(px(12.0))
            .text_color(move || theme().muted_foreground),
        );
    let submit_state = state;
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            nsh_core::t!("common.cancel"),
            busy,
            move || cancel(),
        ))
        .child(button_primary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("backups.creating")
                } else {
                    nsh_core::t!("backups.create")
                }
            },
            move || {
                state.busy.get()
                    || read_only()
                    || form.kind.with(|kind| match kind.as_str() {
                        "website" => {
                            state.targets_loading.get()
                                || state.website_target_error.with(Option::is_some)
                        }
                        "database" => {
                            state.targets_loading.get()
                                || state.database_target_error.with(Option::is_some)
                        }
                        _ => false,
                    })
            },
            move || submit_state.create(form),
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("backups.create_title"), 580.0, on_close, body)
            .badge(nsh_core::t!("dlginfra_badge_create"), Tone::Info)
            .footer(footer),
    )
}

/// 删除备份：原生 alert_dialog 承接确认，只有明确选择删除才发请求。
fn confirm_delete(state: BackupState, job: BackupJob) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.drop_confirm();
    let shown = alert_dialog()
        .title(nsh_core::t!("backups.delete_title"))
        .description(nsh_core::t!("backups.delete_desc", name = job.name.clone()))
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("delete", nsh_core::t!("backups.delete"))
        .close_on_escape(true)
        .show();
    let Some(closer) = shown.closer() else {
        return;
    };
    let seq = state.confirm_seq.get_untracked() + 1;
    state.confirm_seq.set(seq);
    state.confirm.set(Some(closer));
    spawn(async move {
        let reply = shown.await;
        if state.confirm_seq.get_untracked() != seq {
            return;
        }
        state.confirm.set(None);
        if reply.is_ok_and(|answer| answer.action.as_deref() == Some("delete")) {
            state.remove(job);
        }
    });
}

fn inspect_modal(
    state: BackupState,
    job: BackupJob,
    detail: Rc<BackupDetail>,
    restore: bool,
) -> impl IntoElement {
    const PAGE_SIZE: usize = 10;
    let title = if restore {
        nsh_core::t!("backups.restore_title")
    } else {
        nsh_core::t!("backups.details")
    };
    let page = signal(0usize);
    let ack = signal(false);
    let count = detail.entries.len();
    let pages = count.div_ceil(PAGE_SIZE).max(1);
    let rows = detail.clone();
    let job_status_label = status_label(&job.status);
    let job_status_tone = status_tone(&job.status);
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            copyable(
                td(job.filename.clone()),
                nsh_core::t!("infra5_backup_filename"),
                job.filename.clone(),
            ),
            action_group()
                .child(kind_badge(&job.kind))
                .child(status_badge(job_status_label, move || job_status_tone)),
        ))
        .child(copyable(
            td_muted(format!("#{}", job.id)),
            nsh_core::t!("infra5_id"),
            job.id.to_string(),
        ))
        .child(copyable(
            td_muted(format!("SHA-256  {}", detail.sha256)),
            "SHA-256".to_string(),
            detail.sha256.clone(),
        ));
    if job.kind == "system" {
        let (key, tone) = match detail.key_compatible {
            Some(true) => ("backups.key_match", Tone::Success),
            Some(false) => ("backups.key_mismatch", Tone::Danger),
            None => ("backups.key_unknown", Tone::Muted),
        };
        body = body.child(inline_alert(nsh_core::t!(key), move || tone));
        if let Some(fp) = &detail.key_fingerprint {
            let prefix: String = fp.chars().take(16).collect();
            body = body.child(copyable(
                td_muted(nsh_core::t!("backups.key_id", id = prefix)),
                nsh_core::t!("infra5_fingerprint_prefix"),
                prefix,
            ));
        }
    }
    body = body
        .child(toolbar(
            td(move || {
                nsh_core::t!(
                    "backups.entry_count",
                    count = count,
                    page = page.get() + 1,
                    pages = pages
                )
            }),
            action_group()
                .child(icon_button(
                    Icon::ArrowLeft,
                    nsh_core::t!("backups.prev"),
                    || false,
                    move || page.get() == 0,
                    move || page.update(|p| *p = p.saturating_sub(1)),
                ))
                .child(icon_button(
                    Icon::ArrowRight,
                    nsh_core::t!("backups.next"),
                    || false,
                    move || page.get() + 1 >= pages,
                    move || page.update(|p| *p = (*p + 1).min(pages - 1)),
                )),
        ))
        .child(dynamic(move || {
            if rows.entries.is_empty() {
                return empty_state(
                    nsh_core::t!("infra3_backup_entries_empty_title"),
                    Some(nsh_core::t!("infra3_backup_entries_empty_desc")),
                    None,
                )
                .into_element();
            }
            let start = page.get() * PAGE_SIZE;
            let header = table_header().w_full().min_w(px(0.0)).flex_col().child(
                table_row()
                    .w_full()
                    .min_w(px(0.0))
                    .h(px(34.0))
                    .flex_none()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().background)
                    .child(
                        table_head()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(th(nsh_core::t!("backups.th_name"))),
                    )
                    .child(
                        table_head()
                            .w(px(88.0))
                            .flex_none()
                            .child(th(nsh_core::t!("backups.th_size"))),
                    ),
            );
            let mut items = table_body().w_full().min_w(px(0.0)).flex_col();
            for entry in rows.entries.iter().skip(start).take(PAGE_SIZE) {
                let size = format_size(entry.size_bytes);
                items = items.child(
                    table_row()
                        .w_full()
                        .min_w(px(0.0))
                        .items_center()
                        .gap(px(12.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(move || theme().border)
                        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
                        .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
                            td(entry.name.clone()),
                            nsh_core::t!("infra5_path"),
                            entry.name.clone(),
                        )))
                        .child(table_cell().w(px(88.0)).flex_none().child(td_muted(size))),
                );
            }
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().card)
                .overflow_hidden()
                .accessibility_label(nsh_core::t!("backups.entries_table_label"))
                .child(header)
                .child(items)
                .into_element()
        }));
    let close = close_handler(state);
    let can_restore = detail.can_restore();
    if restore {
        body = body
            .child(inline_alert(
                nsh_core::t!("backups.restore_warning"),
                || Tone::Warning,
            ))
            .child(
                text(nsh_core::t!(
                    "backups.restore_desc",
                    name = job.name,
                    kind = kind_label(&job.kind),
                    target = job.target_name
                ))
                .text_size(px(13.0))
                .text_color(move || theme().foreground),
            )
            .child(dynamic(move || state.dialog_error.get().map(error_state)))
            .child(
                nsh_base::checkbox()
                    .accessibility_label(nsh_core::t!("backups.restore_ack"))
                    .disabled(move || state.busy.get() || !can_restore)
                    .checked(move || ack.get())
                    .on_change(move |checked: &bool| ack.set(*checked))
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        text(nsh_core::t!("backups.restore_ack"))
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    ),
            );
    }
    if restore && !can_restore && detail.key_compatible != Some(false) {
        body = body.child(error_state(nsh_core::t!("infra5_restore_invalid_digest")));
    }
    let mut frame = ModalFrame::new(title, 580.0, close.clone(), body);
    if restore {
        frame = frame.badge(nsh_core::t!("dlginfra_badge_restore"), Tone::Success);
        let restore_disabled =
            move || !can_restore || state.busy.get() || !ack.get() || read_only();
        let restore_label = move || {
            if state.busy.get() {
                nsh_core::t!("backups.restoring")
            } else {
                nsh_core::t!("backups.restore_confirm")
            }
        };
        let restore_detail = detail.clone();
        let job_id = job.id;
        frame = frame.footer(
            action_group()
                .w_full()
                .justify_end()
                .child(button_secondary_state(
                    nsh_core::t!("common.cancel"),
                    move || state.busy.get(),
                    move || close(),
                ))
                .child(danger_confirm(restore_label, restore_disabled, move || {
                    state.restore(job_id, &restore_detail, ack);
                })),
        );
    } else {
        let upload_job = job.clone();
        frame = frame.footer(
            action_group()
                .w_full()
                .justify_end()
                .child(button_secondary_state(
                    nsh_core::t!("backups.upload_title"),
                    move || state.busy.get() || read_only(),
                    move || targets::open_upload(state, upload_job.clone()),
                )),
        );
    }
    modal_frame(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    #[test]
    fn create_form_validates_kind_target_and_name() {
        crate::with_page_owner(|| {
            let targets = Targets {
                websites: vec![TargetItem {
                    id: 4,
                    name: "demo".into(),
                    driver: String::new(),
                }],
                databases: vec![TargetItem {
                    id: 9,
                    name: "local".into(),
                    driver: "sqlite".into(),
                }],
            };
            let form = CreateForm::new();
            let body = form.payload(&targets).unwrap();
            assert_eq!(body["kind"], "system");
            assert!(body.get("target_id").is_none());

            form.kind.set("website".into());
            assert!(form.payload(&targets).is_err());
            form.target_id.set("4".into());
            assert_eq!(form.payload(&targets).unwrap()["target_id"], "4");

            form.kind.set("database".into());
            form.target_id.set("9".into());
            form.name.set("nightly-01".into());
            form.note.set("每日备份".into());
            let body = form.payload(&targets).unwrap();
            assert_eq!(body["name"], "nightly-01");
            assert_eq!(body["note"], "每日备份");

            for bad in ["../x", ".hidden", "a..b", "a/b", "a:b", "中文"] {
                form.name.set(bad.into());
                assert!(form.payload(&targets).is_err(), "name {bad}");
            }
            form.name.set(String::new());
            form.target_id.set("999".into());
            assert!(form.payload(&targets).is_err());
        });
    }

    #[test]
    fn mismatched_master_key_or_incomplete_review_rejects_restore() {
        let mut detail = BackupDetail {
            sha256: "0a".repeat(32),
            ..Default::default()
        };
        assert!(
            detail.can_restore(),
            "legacy archive goes through server preflight"
        );
        detail.key_compatible = Some(false);
        assert!(!detail.can_restore());
        detail.key_compatible = Some(true);
        assert!(detail.can_restore());
        detail.sha256.clear();
        assert!(!detail.can_restore());
    }

    #[test]
    fn helpers_format_labels_and_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1536), "1.5 KB");
        crate::with_page_owner(|| {
            assert_eq!(
                kind_label("system"),
                nsh_core::t!("backups.kind_system").to_string()
            );
        });
        assert_eq!(status_tone("completed"), Tone::Success);
        assert_eq!(status_tone("running"), Tone::Success);
        assert_eq!(status_tone("failed"), Tone::Danger);
        assert_eq!(status_tone(""), Tone::Muted);
    }

    #[component]
    fn BackupSurface() -> impl IntoElement {
        let state = BackupState::new();
        state.items.set(vec![BackupJob {
            id: 1,
            kind: "website".into(),
            target_id: "4".into(),
            name: "site-demo".into(),
            filename: "website-123-abcd.tar.gz".into(),
            size_bytes: 2048,
            status: "completed".into(),
            created_at: 1_700_000_000,
            finished_at: Some(1_700_000_001),
            note: "手动".into(),
            target_name: "demo".into(),
            download_url: String::new(),
        }]);
        page_view(state)
    }

    #[test]
    fn rendered_page_shows_backup_list_and_create_dialog() {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<BackupSurface>(|| ()));
        let mounted = core.commit().unwrap().items;
        let has = |items: &[MountItem], key: &str| {
            items
                .iter()
                .any(|item| matches!(item, MountItem::Text { text, .. } if text.text.contains(key)))
        };
        assert!(has(&mounted, "backups.create"));
        assert!(has(&mounted, "site-demo") && has(&mounted, "demo (#4)"));
        assert!(has(&mounted, "2.0 KB"));
        let mut node = mounted
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::Text { id, text, .. } if text.text.ends_with("backups.create") => {
                    Some(*id)
                }
                _ => None,
            })
            .unwrap();
        while !core.listens(node, EventKind::Press) {
            node = mounted
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .unwrap();
        }
        core.component_event(node, EventKind::Press, &EventPayload::None);
        let changes = core.commit().unwrap().items;
        assert!(has(&changes, "backups.create_title"));
        assert!(has(&changes, "backups.field_kind"));
    }
}
