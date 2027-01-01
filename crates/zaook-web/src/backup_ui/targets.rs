//! 远程备份目标（S3 / WebDAV）前端子视图与弹窗。

use super::*;

pub(super) const TARGETS_API: &str = "/api/v1/backup-targets";

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct RemoteTarget {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub enabled: bool,
    pub has_secret: bool,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub base_url: String,
    pub prefix: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_check_at: Option<i64>,
    pub last_check_status: Option<String>,
    pub last_check_detail: Option<String>,
}

#[derive(Deserialize)]
struct RemoteTargetList {
    #[serde(default)]
    items: Vec<RemoteTarget>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct RemoteObject {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
}

#[derive(Deserialize)]
struct RemoteObjectList {
    #[serde(default)]
    items: Vec<RemoteObject>,
}

#[derive(Deserialize)]
struct TestResult {
    ok: bool,
    detail: String,
}

#[derive(Deserialize)]
struct RemoteCopyView {
    remote_key: String,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct TargetForm {
    id: Option<i64>,
    kind: Signal<String>,
    name: Signal<String>,
    enabled: Signal<bool>,
    endpoint: Signal<String>,
    region: Signal<String>,
    bucket: Signal<String>,
    base_url: Signal<String>,
    prefix: Signal<String>,
    access_key: Signal<String>,
    secret_key: Signal<String>,
    username: Signal<String>,
    password: Signal<String>,
    error: Message,
}

impl TargetForm {
    pub(super) fn new_create() -> Self {
        Self {
            id: None,
            kind: signal("s3".into()),
            name: signal(String::new()),
            enabled: signal(true),
            endpoint: signal(String::new()),
            region: signal("us-east-1".into()),
            bucket: signal(String::new()),
            base_url: signal(String::new()),
            prefix: signal(String::new()),
            access_key: signal(String::new()),
            secret_key: signal(String::new()),
            username: signal(String::new()),
            password: signal(String::new()),
            error: signal(None),
        }
    }

    pub(super) fn from_target(t: &RemoteTarget) -> Self {
        Self {
            id: Some(t.id),
            kind: signal(t.kind.clone()),
            name: signal(t.name.clone()),
            enabled: signal(t.enabled),
            endpoint: signal(t.endpoint.clone()),
            region: signal(if t.region.is_empty() {
                "us-east-1".into()
            } else {
                t.region.clone()
            }),
            bucket: signal(t.bucket.clone()),
            base_url: signal(t.base_url.clone()),
            prefix: signal(t.prefix.clone()),
            access_key: signal(String::new()),
            secret_key: signal(String::new()),
            username: signal(String::new()),
            password: signal(String::new()),
            error: signal(None),
        }
    }

    fn payload(&self) -> Result<Value, String> {
        let name = self.name.get().trim().to_string();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(nsh_core::t!("backups.target_err_name").to_string());
        }
        let kind = self.kind.get().trim().to_ascii_lowercase();
        let prefix = self.prefix.get().trim().trim_end_matches('/').to_string();
        if !valid_prefix(&prefix) {
            return Err(nsh_core::t!("backups.target_err_prefix").to_string());
        }
        let creating = self.id.is_none();
        let enabled = self.enabled.get();

        match kind.as_str() {
            "s3" => {
                let endpoint = self.endpoint.get().trim().trim_end_matches('/').to_string();
                if !valid_http_url(&endpoint) {
                    return Err(nsh_core::t!("backups.target_err_url").to_string());
                }
                let region = self.region.get().trim().to_string();
                if region.is_empty()
                    || region.len() > 64
                    || !region
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(nsh_core::t!("backups.target_err_region").to_string());
                }
                let bucket = self.bucket.get().trim().to_string();
                if !valid_bucket(&bucket) {
                    return Err(nsh_core::t!("backups.target_err_bucket").to_string());
                }
                let ak = self.access_key.get().trim().to_string();
                let sk = self.secret_key.get().trim().to_string();
                if creating && (ak.is_empty() || sk.is_empty()) {
                    return Err(nsh_core::t!("backups.target_err_secret").to_string());
                }
                Ok(json!({
                    "kind": "s3",
                    "name": name,
                    "enabled": enabled,
                    "endpoint": endpoint,
                    "region": region,
                    "bucket": bucket,
                    "prefix": prefix,
                    "access_key": ak,
                    "secret_key": sk,
                }))
            }
            "webdav" => {
                let base_url = self.base_url.get().trim().trim_end_matches('/').to_string();
                if !valid_http_url(&base_url) {
                    return Err(nsh_core::t!("backups.target_err_url").to_string());
                }
                let user = self.username.get().trim().to_string();
                let pass = self.password.get().trim().to_string();
                if creating && (user.is_empty() || pass.is_empty()) {
                    return Err(nsh_core::t!("backups.target_err_secret").to_string());
                }
                Ok(json!({
                    "kind": "webdav",
                    "name": name,
                    "enabled": enabled,
                    "base_url": base_url,
                    "prefix": prefix,
                    "username": user,
                    "password": pass,
                }))
            }
            _ => Err(nsh_core::t!("backups.target_err_name").to_string()),
        }
    }
}

fn valid_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && url.len() <= 512
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && !url.contains(['?', '#', '\\'])
}

fn valid_bucket(bucket: &str) -> bool {
    let bytes = bucket.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-')
        && bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !bucket.contains("..")
}

fn valid_prefix(prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if prefix.len() > 256
        || prefix.starts_with('/')
        || prefix.chars().any(char::is_control)
        || prefix.contains(['\\', '?', '#'])
    {
        return false;
    }
    prefix
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn target_kind_label(kind: &str) -> String {
    match kind {
        "s3" => nsh_core::t!("backups.target_kind_s3").to_string(),
        "webdav" => nsh_core::t!("backups.target_kind_webdav").to_string(),
        "" => nsh_core::t!("common.unknown"),
        other => other.to_string(),
    }
}

fn target_location(target: &RemoteTarget) -> String {
    let base = if target.kind == "s3" {
        if target.bucket.is_empty() {
            target.endpoint.clone()
        } else {
            format!("{}/{}", target.endpoint, target.bucket)
        }
    } else {
        target.base_url.clone()
    };
    if target.prefix.is_empty() {
        base
    } else {
        format!("{base}/{}", target.prefix)
    }
}

fn check_status_tone(status: Option<&str>) -> Tone {
    match status {
        Some("ok") => Tone::Success,
        Some("error") => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn check_status_label(status: Option<&str>) -> String {
    match status {
        Some("ok") => nsh_core::t!("backups.target_status_ok").to_string(),
        Some("error") => nsh_core::t!("backups.target_status_error").to_string(),
        _ => nsh_core::t!("backups.target_status_never").to_string(),
    }
}

pub(super) async fn fetch_targets() -> Result<Vec<RemoteTarget>, String> {
    crate::api_get_authed::<RemoteTargetList>(TARGETS_API)
        .await
        .map(|list| list.items)
}

fn save_target(state: BackupState, form: TargetForm) {
    let payload = match form.payload() {
        Ok(val) => val,
        Err(err) => {
            form.error.set(Some(err.into()));
            return;
        }
    };
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    form.error.set(None);
    let edit_id = form.id;
    spawn(async move {
        let res = match edit_id {
            Some(id) => {
                crate::api_put_authed::<RemoteTarget>(&format!("{TARGETS_API}/{id}"), &payload)
                    .await
            }
            None => crate::api_post_authed::<RemoteTarget>(TARGETS_API, &payload).await,
        };
        match res {
            Ok(saved) => {
                state.dialog.set(None);
                state.notice.set(Some(SharedString::from(nsh_core::t!(
                    "backups.target_saved",
                    name = saved.name
                ))));
                state.load_remote_targets();
            }
            Err(err) => form.error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

fn delete_target(state: BackupState, target: RemoteTarget) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.dialog_error.set(None);
    state.notice.set(None);
    spawn(async move {
        match crate::api_delete_ok_authed(&format!("{TARGETS_API}/{}", target.id)).await {
            Ok(()) => {
                state.dialog.set(None);
                state.notice.set(Some(SharedString::from(nsh_core::t!(
                    "backups.target_deleted",
                    name = target.name
                ))));
                state.load_remote_targets();
            }
            Err(err) => state.dialog_error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

fn test_target(state: BackupState, target: RemoteTarget) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.error.set(None);
    state.notice.set(None);
    spawn(async move {
        match crate::api_post_authed::<TestResult>(
            &format!("{TARGETS_API}/{}/test", target.id),
            &json!({}),
        )
        .await
        {
            Ok(res) => {
                if res.ok {
                    state.notice.set(Some(SharedString::from(nsh_core::t!(
                        "backups.target_test_ok",
                        name = target.name
                    ))));
                } else {
                    state.error.set(Some(SharedString::from(nsh_core::t!(
                        "backups.target_test_failed",
                        detail = res.detail
                    ))));
                }
                state.load_remote_targets();
            }
            Err(err) => state.error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

pub(super) fn open_objects(state: BackupState, target: RemoteTarget) {
    if state.busy.get_untracked() {
        return;
    }
    state.busy.set(true);
    let error = if state.dialog.with_untracked(Option::is_some) {
        state.dialog_error
    } else {
        state.error
    };
    error.set(None);
    spawn(async move {
        match crate::api_get_authed::<RemoteObjectList>(&format!(
            "{TARGETS_API}/{}/objects",
            target.id
        ))
        .await
        {
            Ok(list) => state.open(Dialog::RemoteObjects {
                target,
                objects: Rc::new(list.items),
            }),
            Err(err) => error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

fn fetch_remote_object(state: BackupState, target_id: i64, key: String) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    state.dialog_error.set(None);
    spawn(async move {
        match crate::api_post_authed::<BackupJob>(
            &format!("{TARGETS_API}/{target_id}/fetch"),
            &json!({ "key": key }),
        )
        .await
        {
            Ok(job) => {
                state.dialog.set(None);
                state.notice.set(Some(SharedString::from(nsh_core::t!(
                    "backups.objects_fetched",
                    name = job.name
                ))));
                state.load();
            }
            Err(err) => state.dialog_error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

pub(super) fn open_upload(state: BackupState, job: BackupJob) {
    let default_target = state
        .remote_targets
        .with(|list| list.iter().find(|t| t.enabled).map(|t| t.id.to_string()))
        .unwrap_or_default();
    state.open(Dialog::RemoteUpload {
        job,
        target_id: signal(default_target),
        error: signal(None),
    });
}

fn submit_upload(state: BackupState, job_id: i64, target_id: Signal<String>, error: Message) {
    let Ok(tid) = target_id.get_untracked().trim().parse::<i64>() else {
        error.set(Some(nsh_core::t!("backups.target_err_select").into()));
        return;
    };
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.busy.set(true);
    error.set(None);
    spawn(async move {
        match crate::api_post_authed::<RemoteCopyView>(
            &format!("{API}/{job_id}/remote-upload"),
            &json!({ "target_id": tid }),
        )
        .await
        {
            Ok(copy) => {
                state.dialog.set(None);
                state.notice.set(Some(SharedString::from(nsh_core::t!(
                    "backups.upload_done",
                    key = copy.remote_key
                ))));
            }
            Err(err) => error.set(Some(err.into())),
        }
        state.busy.set(false);
    });
}

pub(super) fn targets_view(state: BackupState) -> View {
    let table = dynamic(move || {
        let rows = state.remote_targets.get();
        if rows.is_empty() {
            if state.remote_loading.get() {
                return table_panel().child(loading_state(nsh_core::t!("infra3_targets_loading")));
            }
            if state.remote_error.with(Option::is_some) {
                return view();
            }
            return table_panel().child(empty_state(
                nsh_core::t!("infra3_target_empty_title"),
                Some(nsh_core::t!("backups.target_empty_desc")),
                Some(
                    button_primary_state(
                        nsh_core::t!("backups.target_create"),
                        move || state.remote_loading.get() || state.busy.get() || read_only(),
                        move || {
                            state
                                .dialog
                                .set(Some(Dialog::TargetForm(TargetForm::new_create())))
                        },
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
                        .w(px(160.0))
                        .flex_none()
                        .child(th(nsh_core::t!("backups.target_th_name"))),
                )
                .child(
                    table_head()
                        .w(px(120.0))
                        .flex_none()
                        .child(th(nsh_core::t!("backups.target_th_kind"))),
                )
                .child(
                    table_head()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(nsh_core::t!("backups.target_th_location"))),
                )
                .child(
                    table_head()
                        .w(px(200.0))
                        .flex_none()
                        .child(th(nsh_core::t!("backups.target_th_check"))),
                )
                .child(
                    table_head()
                        .w(px(240.0))
                        .flex_none()
                        .justify_end()
                        .child(th(nsh_core::t!("backups.target_th_actions"))),
                ),
        );
        view().w_full().min_w(px(0.0)).child(
            scroll().horizontal().w_full().min_w(px(0.0)).child(
                table()
                    .w_full()
                    .min_w(px(900.0))
                    .flex_col()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().card)
                    .overflow_hidden()
                    .accessibility_label(nsh_core::t!("backups.target_table_label"))
                    .child(header)
                    .child(
                        table_body()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .children(rows.into_iter().map(|target| target_row(state, target))),
                    ),
            ),
        )
    });

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(alerts(state.error, state.notice))
        .child(dynamic(move || state.remote_error.get().map(error_state)))
        .child(card().child(dynamic(move || {
            let (total, ok, error) = state.remote_targets.with(|list| {
                let ok = list
                    .iter()
                    .filter(|target| target.last_check_status.as_deref() == Some("ok"))
                    .count();
                let error = list
                    .iter()
                    .filter(|target| target.last_check_status.as_deref() == Some("error"))
                    .count();
                (list.len(), ok, error)
            });
            action_group()
                .child(status_badge(
                    nsh_core::t!("backups.target_summary", total = total),
                    || Tone::Info,
                ))
                .child(status_badge(
                    format!("{} {ok}", nsh_core::t!("backups.target_status_ok")),
                    move || if ok > 0 { Tone::Success } else { Tone::Muted },
                ))
                .child(status_badge(
                    format!("{} {error}", nsh_core::t!("backups.target_status_error")),
                    move || if error > 0 { Tone::Danger } else { Tone::Muted },
                ))
        })))
        .child(table)
}

fn target_row(state: BackupState, target: RemoteTarget) -> impl IntoElement {
    let name = target.name.clone();
    let enabled = target.enabled;
    let kind = target_kind_label(&target.kind);
    let kind_tone = if matches!(target.kind.as_str(), "s3" | "webdav") {
        Tone::Info
    } else {
        Tone::Muted
    };
    let location = target_location(&target);
    let check_tone = check_status_tone(target.last_check_status.as_deref());
    let check_label = check_status_label(target.last_check_status.as_deref());
    let check_sub = target
        .last_check_detail
        .clone()
        .or_else(|| target.last_check_at.map(format_time))
        .unwrap_or_default();

    let t_test = target.clone();
    let t_obj = target.clone();
    let t_edit = target.clone();
    let t_del = target;
    let busy = move || state.remote_loading.get() || state.busy.get();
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
                .w(px(160.0))
                .flex_none()
                .flex_col()
                .gap(px(2.0))
                .child(with_tip(td(name.clone()), name))
                .child(status_badge(
                    if enabled {
                        nsh_core::t!("infra4_backup_target_enabled")
                    } else {
                        nsh_core::t!("backups.target_disabled")
                    },
                    move || if enabled { Tone::Success } else { Tone::Danger },
                )),
        )
        .child(
            table_cell()
                .w(px(120.0))
                .flex_none()
                .child(status_badge(kind, move || kind_tone)),
        )
        .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
            td_muted(location.clone()),
            nsh_core::t!("backups.target_th_location"),
            location,
        )))
        .child(
            table_cell()
                .w(px(200.0))
                .flex_none()
                .flex_col()
                .gap(px(2.0))
                .child(status_badge(check_label, move || check_tone))
                .child(with_tip(td_muted(check_sub.clone()), check_sub)),
        )
        .child(
            table_cell().w(px(240.0)).flex_none().child(
                action_group()
                    .w_full()
                    .justify_end()
                    .child(button_secondary_state(
                        move || {
                            if state.busy.get() {
                                nsh_core::t!("infra4_processing")
                            } else {
                                nsh_core::t!("backups.target_test")
                            }
                        },
                        disabled,
                        move || test_target(state, t_test.clone()),
                    ))
                    .child(button_secondary_state(
                        nsh_core::t!("backups.target_objects"),
                        busy,
                        move || open_objects(state, t_obj.clone()),
                    ))
                    .child(
                        icon_button(
                            Icon::Pencil,
                            nsh_core::t!("backups.target_edit"),
                            || false,
                            disabled,
                            move || {
                                state.open(Dialog::TargetForm(TargetForm::from_target(&t_edit)))
                            },
                        )
                        .disabled(disabled)
                        .tooltip(tip(nsh_core::t!("backups.target_edit"))),
                    )
                    .child(
                        icon_button_danger(
                            Icon::Trash2,
                            nsh_core::t!("backups.delete"),
                            disabled,
                            move || confirm_delete_target(state, t_del.clone()),
                        )
                        .disabled(disabled)
                        .tooltip(tip(nsh_core::t!("backups.delete"))),
                    ),
            ),
        )
}

pub(super) fn form_modal(state: BackupState, form: TargetForm) -> impl IntoElement {
    let editing = form.id.is_some();
    let title = if editing {
        nsh_core::t!("backups.target_edit_title")
    } else {
        nsh_core::t!("backups.target_create_title")
    };
    let (badge_label, badge_tone) = if editing {
        (nsh_core::t!("dlginfra_badge_edit"), Tone::Info)
    } else {
        (nsh_core::t!("dlginfra_badge_create"), Tone::Info)
    };
    let on_close = close_handler(state);
    let cancel = on_close.clone();
    let busy = move || state.busy.get();
    let kind_items = vec![
        SelectItem::new("s3", nsh_core::t!("backups.target_kind_s3")),
        SelectItem::new("webdav", nsh_core::t!("backups.target_kind_webdav")),
    ];
    let secret_help = if editing {
        Some(nsh_core::t!("backups.target_secret_keep"))
    } else {
        None
    };
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || form.error.get().map(error_state)))
        .child(form_grid().child(form_cell(choice_field(
            nsh_core::t!("backups.target_field_kind"),
            form.kind,
            kind_items,
            busy,
            |_| {},
        ))))
        .child(form_grid().child(form_cell(field_group(
            nsh_core::t!("backups.target_field_name"),
            text_field(
                nsh_core::t!("backups.target_field_name_hint"),
                form.name,
                move |v| form.name.set(v),
            ),
            None,
        ))))
        .child(dynamic(move || {
            if form.kind.get() == "webdav" {
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_base_url"),
                        text_field(
                            nsh_core::t!("backups.target_field_base_url_hint"),
                            form.base_url,
                            move |v| form.base_url.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_prefix"),
                        text_field(
                            nsh_core::t!("backups.target_field_prefix_hint"),
                            form.prefix,
                            move |v| form.prefix.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_username"),
                        text_field(String::new(), form.username, move |v| form.username.set(v)),
                        secret_help.clone(),
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_password"),
                        crate::ui::password_field(String::new(), form.password, move |v| {
                            form.password.set(v)
                        }),
                        secret_help.clone(),
                    ))))
                    .into_element()
            } else {
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_endpoint"),
                        text_field(
                            nsh_core::t!("backups.target_field_endpoint_hint"),
                            form.endpoint,
                            move |v| form.endpoint.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_region"),
                        text_field(
                            nsh_core::t!("backups.target_field_region_hint"),
                            form.region,
                            move |v| form.region.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_bucket"),
                        text_field(
                            nsh_core::t!("backups.target_field_bucket_hint"),
                            form.bucket,
                            move |v| form.bucket.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_prefix"),
                        text_field(
                            nsh_core::t!("backups.target_field_prefix_hint"),
                            form.prefix,
                            move |v| form.prefix.set(v),
                        ),
                        None,
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_access_key"),
                        crate::ui::password_field(String::new(), form.access_key, move |v| {
                            form.access_key.set(v)
                        }),
                        secret_help.clone(),
                    ))))
                    .child(form_grid().child(form_cell(field_group(
                        nsh_core::t!("backups.target_field_secret_key"),
                        crate::ui::password_field(String::new(), form.secret_key, move |v| {
                            form.secret_key.set(v)
                        }),
                        secret_help.clone(),
                    ))))
                    .into_element()
            }
        }))
        .child(
            nsh_base::switch()
                .checked(move || form.enabled.get())
                .accessibility_label(nsh_core::t!("backups.target_field_enabled"))
                .disabled(busy)
                .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
                .thumb_class(
                    "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
                )
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(nsh_core::t!("backups.target_field_enabled"))
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
                ),
        );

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
                    nsh_core::t!("common.saving")
                } else {
                    nsh_core::t!("backups.target_save")
                }
            },
            move || state.busy.get() || read_only(),
            move || save_target(state, form),
        ));
    modal_frame(
        ModalFrame::new(title, 600.0, on_close, body)
            .badge(badge_label, badge_tone)
            .subtitle(nsh_core::t!("infra3_target_form_hint"))
            .footer(footer),
    )
}

/// 删除远程目标：原生 alert_dialog 承接确认，只有明确选择删除才发请求。
pub(super) fn confirm_delete_target(state: BackupState, target: RemoteTarget) {
    if state.busy.get_untracked() || read_only() {
        return;
    }
    state.drop_confirm();
    let shown = alert_dialog()
        .title(nsh_core::t!("backups.target_delete_title"))
        .description(nsh_core::t!(
            "backups.target_delete_desc",
            name = target.name.clone()
        ))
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
            delete_target(state, target);
        }
    });
}

pub(super) fn objects_modal(
    state: BackupState,
    target: RemoteTarget,
    objects: Rc<Vec<RemoteObject>>,
) -> impl IntoElement {
    let title = nsh_core::t!("backups.objects_title", name = target.name.clone());
    let on_close = close_handler(state);
    let target_id = target.id;
    let refresh_target = target.clone();
    let refresh_empty = target.clone();
    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(copyable(
            td_muted(format!("#{target_id}")),
            nsh_core::t!("infra5_id"),
            target_id.to_string(),
        ))
        .child(dynamic(move || state.dialog_error.get().map(error_state)));
    if objects.is_empty() {
        body = body.child(empty_state(
            nsh_core::t!("infra3_objects_empty_title"),
            Some(nsh_core::t!("infra3_objects_empty_desc")),
            Some(
                button_secondary_state(
                    nsh_core::t!("common.refresh"),
                    move || state.busy.get(),
                    move || open_objects(state, refresh_empty.clone()),
                )
                .into_element(),
            ),
        ));
    } else {
        let mut table = table_panel().child(
            table_head()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(th(nsh_core::t!("infra3_objects_th_key"))),
                )
                .child(
                    view()
                        .w(px(88.0))
                        .flex_none()
                        .child(th(nsh_core::t!("backups.th_size"))),
                )
                .child(
                    view()
                        .w(px(110.0))
                        .flex_none()
                        .justify_end()
                        .child(th(nsh_core::t!("backups.th_actions"))),
                ),
        );
        for obj in objects.iter() {
            let key_for_fetch = obj.key.clone();
            table = table.child(
                table_row()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(copyable(
                                td(obj.key.clone()),
                                nsh_core::t!("infra3_objects_th_key"),
                                obj.key.clone(),
                            ))
                            .child(with_tip(
                                td_muted(obj.last_modified.clone()),
                                obj.last_modified.clone(),
                            )),
                    )
                    .child(
                        view()
                            .w(px(88.0))
                            .flex_none()
                            .child(td(format_size(obj.size))),
                    )
                    .child(view().w(px(110.0)).flex_none().justify_end().child(
                        button_secondary_state(
                            move || {
                                if state.busy.get() {
                                    nsh_core::t!("infra4_processing")
                                } else {
                                    nsh_core::t!("backups.objects_fetch")
                                }
                            },
                            move || state.busy.get() || read_only(),
                            move || fetch_remote_object(state, target_id, key_for_fetch.clone()),
                        ),
                    )),
            );
        }
        body = body.child(table);
    }
    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            move || {
                if state.busy.get() {
                    nsh_core::t!("infra4_processing")
                } else {
                    nsh_core::t!("common.refresh")
                }
            },
            move || state.busy.get(),
            move || open_objects(state, refresh_target.clone()),
        ));
    modal_frame(ModalFrame::new(title, 680.0, on_close, body).footer(footer))
}

pub(super) fn upload_modal(
    state: BackupState,
    job: BackupJob,
    target_id: Signal<String>,
    error: Message,
) -> impl IntoElement {
    let on_close = close_handler(state);
    let cancel = on_close.clone();
    let busy = move || state.busy.get();
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || error.get().map(error_state)))
        .child(
            text(nsh_core::t!("backups.upload_desc", name = job.name.clone()))
                .text_size(px(13.0))
                .text_color(move || theme().foreground),
        )
        .child(dynamic(move || {
            if state.remote_loading.get() {
                return loading_state(nsh_core::t!("infra3_targets_loading"));
            }
            if let Some(message) = state.remote_error.get() {
                return view()
                    .flex_col()
                    .items_start()
                    .gap(px(8.0))
                    .child(error_state(message))
                    .child(button_secondary_state(
                        nsh_core::t!("common.refresh"),
                        busy,
                        move || state.load_remote_targets(),
                    ));
            }
            let items: Vec<SelectItem> = state.remote_targets.with(|list| {
                list.iter()
                    .filter(|target| target.enabled)
                    .map(|target| {
                        SelectItem::new(
                            target.id.to_string(),
                            format!("{} ({})", target.name, target_kind_label(&target.kind)),
                        )
                    })
                    .collect()
            });
            if items.is_empty() {
                return empty_state(
                    nsh_core::t!("backups.upload_none"),
                    None,
                    Some(
                        button_secondary_state(
                            nsh_core::t!("infra3_upload_go_targets"),
                            busy,
                            move || {
                                state.dialog.set(None);
                                state.tab.set(Tab::Targets);
                                state.load_remote_targets();
                            },
                        )
                        .into_element(),
                    ),
                );
            }
            form_grid().child(form_cell(choice_field(
                nsh_core::t!("backups.upload_target"),
                target_id,
                items,
                busy,
                |_| {},
            )))
        }));
    let job_id = job.id;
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
                    nsh_core::t!("infra4_submitting")
                } else {
                    nsh_core::t!("backups.upload_submit")
                }
            },
            move || {
                state.remote_loading.get()
                    || state.remote_error.with(Option::is_some)
                    || state.busy.get()
                    || read_only()
                    || !state
                        .remote_targets
                        .with(|list| list.iter().any(|target| target.enabled))
            },
            move || submit_upload(state, job_id, target_id, error),
        ));
    modal_frame(
        ModalFrame::new(nsh_core::t!("backups.upload_title"), 500.0, on_close, body).footer(footer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_form_validates_s3_and_webdav_create_and_edit() {
        crate::with_page_owner(|| {
            let form = TargetForm::new_create();
            assert!(form.payload().is_err());

            form.name.set("offsite-s3".into());
            form.endpoint.set("https://s3.example.com/".into());
            form.region.set("us-east-1".into());
            form.bucket.set("my-backups".into());
            form.prefix.set("prod/daily/".into());
            // Missing secrets on create.
            assert!(form.payload().is_err());

            form.access_key.set("ak".into());
            form.secret_key.set("sk".into());
            let body = form.payload().unwrap();
            assert_eq!(body["kind"], "s3");
            assert_eq!(body["endpoint"], "https://s3.example.com");
            assert_eq!(body["prefix"], "prod/daily");

            // Invalid prefix rejected.
            form.prefix.set("../escape".into());
            assert!(form.payload().is_err());
            form.prefix.set("prod".into());

            // Invalid bucket rejected.
            form.bucket.set("BAD_BUCKET".into());
            assert!(form.payload().is_err());
            form.bucket.set("my-backups".into());

            // Invalid scheme rejected.
            form.endpoint.set("ftp://s3.example.com".into());
            assert!(form.payload().is_err());

            // Edit mode allows blank secrets.
            let existing = RemoteTarget {
                id: 7,
                kind: "webdav".into(),
                name: "dav-1".into(),
                enabled: true,
                has_secret: true,
                base_url: "https://dav.example.com/root".into(),
                prefix: "bak".into(),
                ..Default::default()
            };
            let edit = TargetForm::from_target(&existing);
            let edit_body = edit.payload().unwrap();
            assert_eq!(edit_body["kind"], "webdav");
            assert_eq!(edit_body["base_url"], "https://dav.example.com/root");
            assert_eq!(edit_body["username"], "");
            assert_eq!(edit_body["password"], "");
        });
    }

    #[test]
    fn target_helpers_format_location_and_status() {
        let s3 = RemoteTarget {
            kind: "s3".into(),
            endpoint: "https://s3.example.com".into(),
            bucket: "vault".into(),
            prefix: "prod".into(),
            ..Default::default()
        };
        assert_eq!(target_location(&s3), "https://s3.example.com/vault/prod");
        let dav = RemoteTarget {
            kind: "webdav".into(),
            base_url: "https://dav.example.com/dav".into(),
            prefix: String::new(),
            ..Default::default()
        };
        assert_eq!(target_location(&dav), "https://dav.example.com/dav");
        assert!(matches!(check_status_tone(Some("ok")), Tone::Success));
        assert!(matches!(check_status_tone(Some("error")), Tone::Danger));
        assert!(matches!(check_status_tone(None), Tone::Muted));
        crate::with_page_owner(|| {
            assert_eq!(
                target_kind_label("s3"),
                nsh_core::t!("backups.target_kind_s3").to_string()
            );
            assert_eq!(
                check_status_label(Some("ok")),
                nsh_core::t!("backups.target_status_ok").to_string()
            );
        });
    }
}
