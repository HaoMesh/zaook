//! ARTEX 风格「发现与复测」子视图。
//! 嵌入在「安全体检」Tab 内，不新增顶层导航页，支持筛选、详情弹窗、状态更新、复测与脱敏导出。

use super::*;

const FINDINGS_API: &str = "/api/v1/security/findings";
const MAX_NOTES_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SecuritySubTab {
    Report,
    Findings,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct FindingRetest {
    pub id: i64,
    pub finding_id: i64,
    pub outcome: String,
    pub evidence: String,
    #[serde(default)]
    pub scan_id: Option<i64>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct SecurityFinding {
    pub id: i64,
    pub code: String,
    pub title: String,
    pub severity: String,
    pub evidence: String,
    pub poe: String,
    pub status: String,
    pub first_seen_at: i64,
    pub last_checked_at: i64,
    pub retest_count: i64,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub latest_retest: Option<FindingRetest>,
    #[serde(default)]
    pub retests: Vec<FindingRetest>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct FindingsData {
    #[serde(default)]
    pub items: Vec<SecurityFinding>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct RetestReply {
    finding: SecurityFinding,
    retest: FindingRetest,
}

pub(super) fn findings_query_path(status: &str, severity: &str) -> String {
    let mut params = Vec::new();
    let st = status.trim();
    if !st.is_empty() {
        params.push(format!("status={}", crate::encode_segment(st)));
    }
    let sev = severity.trim();
    if !sev.is_empty() {
        params.push(format!("severity={}", crate::encode_segment(sev)));
    }
    if params.is_empty() {
        FINDINGS_API.to_string()
    } else {
        format!("{FINDINGS_API}?{}", params.join("&"))
    }
}

pub(super) fn export_findings_url() -> String {
    format!("{}{FINDINGS_API}/export", crate::api_base())
}

pub(super) fn allowed_next_statuses(current: &str, evidence: &str, poe: &str) -> Vec<&'static str> {
    let can_verify = !evidence.trim().is_empty() && poe != "unknown";
    let candidates: &[&'static str] = match current {
        "open" => &["open", "verified", "cannot_confirm", "ignored"],
        "verified" => &["verified", "fixed", "cannot_confirm", "ignored", "open"],
        "cannot_confirm" => &["cannot_confirm", "open", "verified", "ignored"],
        "fixed" => &["fixed", "open", "verified"],
        "ignored" => &["ignored", "open", "verified"],
        _ => &["open"],
    };
    candidates
        .iter()
        .copied()
        .filter(|next| *next != "verified" || can_verify)
        .collect()
}

pub(super) fn validate_update_payload(
    current_status: &str,
    next_status: &str,
    notes: &str,
    evidence: &str,
    poe: &str,
) -> Result<Value, String> {
    let next = next_status.trim();
    if next == "verified" && (evidence.trim().is_empty() || poe == "unknown") {
        return Err(t!("firewall.finding_verified_guard_hint"));
    }
    if !allowed_next_statuses(current_status, evidence, poe).contains(&next) {
        return Err(t!("firewall.finding_invalid_transition"));
    }
    if notes.chars().count() > MAX_NOTES_CHARS || notes.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(t!("firewall.finding_invalid_notes"));
    }
    Ok(json!({
        "status": next,
        "notes": notes.trim(),
    }))
}

pub(super) fn filter_findings<'a>(
    items: &'a [SecurityFinding],
    status: &str,
    severity: &str,
) -> Vec<&'a SecurityFinding> {
    let st = status.trim();
    let sev = severity.trim();
    items
        .iter()
        .filter(|item| {
            (st.is_empty() || item.status == st) && (sev.is_empty() || item.severity == sev)
        })
        .collect()
}

pub(super) fn severity_badge(severity: &str) -> (String, Tone) {
    match severity {
        "critical" => (t!("firewall.scan_severity_critical"), Tone::Danger),
        "high" => (t!("firewall.scan_severity_high"), Tone::Danger),
        "medium" => (t!("firewall.scan_severity_medium"), Tone::Warning),
        "low" => (t!("firewall.scan_severity_low"), Tone::Info),
        "info" => (t!("firewall.scan_severity_info"), Tone::Info),
        _ => (t!("common.unknown"), Tone::Muted),
    }
}

fn mono_block(value: String) -> impl IntoElement {
    text(value)
        .w_full()
        .min_w(px(0.0))
        .font_family(crate::ui::mono_font)
        .text_size(px(12.0))
        .text_color(move || theme().foreground)
}

pub(super) fn poe_badge(poe: &str) -> (String, Tone) {
    match poe {
        "direct" => (t!("firewall.finding_poe_direct"), Tone::Success),
        "inferred" => (t!("firewall.finding_poe_inferred"), Tone::Warning),
        _ => (t!("firewall.finding_poe_unknown"), Tone::Muted),
    }
}

pub(super) fn finding_status_badge(status: &str) -> (String, Tone) {
    match status {
        "verified" => (t!("firewall.finding_status_verified"), Tone::Danger),
        "fixed" => (t!("firewall.finding_status_fixed"), Tone::Success),
        "cannot_confirm" => (t!("firewall.finding_status_cannot_confirm"), Tone::Warning),
        "ignored" => (t!("firewall.finding_status_ignored"), Tone::Muted),
        "open" => (t!("firewall.finding_status_open"), Tone::Warning),
        _ => (t!("common.unknown"), Tone::Muted),
    }
}

pub(super) fn outcome_badge(outcome: &str) -> (String, Tone) {
    match outcome {
        "still_reproducible" => (
            t!("firewall.finding_outcome_still_reproducible"),
            Tone::Danger,
        ),
        "fixed" => (t!("firewall.finding_outcome_fixed"), Tone::Success),
        "cannot_confirm" => (t!("firewall.finding_outcome_cannot_confirm"), Tone::Warning),
        _ => (t!("common.unknown"), Tone::Muted),
    }
}

fn outcome_text(outcome: &str) -> String {
    outcome_badge(outcome).0
}

fn open_url(url: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = url;
    }
}

#[derive(Clone, Copy)]
pub(super) struct FindingsState {
    pub items: Signal<Option<Rc<FindingsData>>>,
    pub status_filter: Signal<SharedString>,
    pub severity_filter: Signal<SharedString>,
    pub loading: Signal<bool>,
    pub retesting_id: Signal<Option<i64>>,
    pub saving: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    pub notice: Signal<Option<SharedString>>,
    pub detail_id: Signal<Option<i64>>,
    pub edit_status: Signal<SharedString>,
    pub edit_notes: Signal<String>,
    pub detail_error: Signal<Option<SharedString>>,
}

impl FindingsState {
    pub(super) fn new() -> Self {
        let state = Self {
            items: signal(None),
            status_filter: signal("".into()),
            severity_filter: signal("".into()),
            loading: signal(false),
            retesting_id: signal(None),
            saving: signal(false),
            error: signal(None),
            notice: signal(None),
            detail_id: signal(None),
            edit_status: signal("".into()),
            edit_notes: signal(String::new()),
            detail_error: signal(None),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    pub(super) fn load(self) {
        self.loading.set(true);
        self.error.set(None);
        let status = self.status_filter.get_untracked();
        let severity = self.severity_filter.get_untracked();
        let path = findings_query_path(status.as_ref(), severity.as_ref());
        spawn(async move {
            match crate::api_get_authed::<FindingsData>(&path).await {
                Ok(data) => self.items.set(Some(Rc::new(data))),
                Err(e) => self.error.set(Some(e.into())),
            }
            self.loading.set(false);
        });
    }

    pub(super) fn set_status_filter(self, value: &'static str) {
        self.status_filter.set(value.into());
        self.load();
    }

    pub(super) fn set_severity_filter(self, value: &'static str) {
        self.severity_filter.set(value.into());
        self.load();
    }

    pub(super) fn clear_filters(self) {
        self.status_filter.set("".into());
        self.severity_filter.set("".into());
        self.load();
    }

    pub(super) fn selected_finding(self) -> Option<SecurityFinding> {
        let id = self.detail_id.get()?;
        self.items
            .with(|data| data.as_ref()?.items.iter().find(|f| f.id == id).cloned())
    }

    pub(super) fn open_detail(self, finding: &SecurityFinding) {
        self.detail_error.set(None);
        self.notice.set(None);
        self.edit_status.set(finding.status.clone().into());
        self.edit_notes.set(finding.notes.clone());
        self.detail_id.set(Some(finding.id));
    }

    pub(super) fn close_detail(self) {
        if !self.saving.get_untracked() && self.retesting_id.get_untracked().is_none() {
            self.detail_id.set(None);
            self.detail_error.set(None);
        }
    }

    fn replace_finding(self, updated: SecurityFinding) {
        let mut list = self
            .items
            .with_untracked(|d| d.as_ref().map(|d| d.items.clone()).unwrap_or_default());
        if let Some(slot) = list.iter_mut().find(|f| f.id == updated.id) {
            *slot = updated;
        } else {
            list.push(updated);
        }
        self.items.set(Some(Rc::new(FindingsData { items: list })));
    }

    pub(super) fn save_detail(self) {
        if self.saving.get_untracked()
            || self.retesting_id.with_untracked(Option::is_some)
            || read_only()
        {
            return;
        }
        let Some(current) = self.selected_finding() else {
            return;
        };
        let next_status = self.edit_status.get_untracked();
        let notes = self.edit_notes.get_untracked();
        let payload = match validate_update_payload(
            &current.status,
            next_status.as_ref(),
            &notes,
            &current.evidence,
            &current.poe,
        ) {
            Ok(body) => body,
            Err(err) => {
                self.detail_error.set(Some(err.into()));
                return;
            }
        };
        self.saving.set(true);
        self.detail_error.set(None);
        self.notice.set(None);
        let id = current.id;
        spawn(async move {
            let path = format!("{FINDINGS_API}/{id}");
            let result = crate::api_patch_authed::<SecurityFinding>(&path, &payload).await;
            self.saving.set(false);
            match result {
                Ok(updated) => {
                    self.edit_status.set(updated.status.clone().into());
                    self.edit_notes.set(updated.notes.clone());
                    self.replace_finding(updated);
                    self.notice.set(Some(t!("firewall.finding_saved").into()));
                }
                Err(e) => self.detail_error.set(Some(e.into())),
            }
        });
    }

    pub(super) fn retest(self, id: i64) {
        if self.retesting_id.with_untracked(Option::is_some)
            || self.saving.get_untracked()
            || read_only()
        {
            return;
        }
        self.retesting_id.set(Some(id));
        self.error.set(None);
        self.detail_error.set(None);
        self.notice.set(None);
        spawn(async move {
            let path = format!("{FINDINGS_API}/{id}/retest");
            let result = crate::api_post_authed::<RetestReply>(&path, &json!({})).await;
            self.retesting_id.set(None);
            match result {
                Ok(reply) => {
                    let outcome = outcome_text(&reply.retest.outcome);
                    if self.detail_id.get_untracked() == Some(id) {
                        self.edit_status.set(reply.finding.status.clone().into());
                    }
                    self.replace_finding(reply.finding);
                    self.notice.set(Some(
                        t!("firewall.finding_retest_done", outcome = outcome).into(),
                    ));
                }
                Err(e) => {
                    if self.detail_id.get_untracked() == Some(id) {
                        self.detail_error.set(Some(e.into()));
                    } else {
                        self.error.set(Some(e.into()));
                    }
                }
            }
        });
    }
}

/// 筛选条里的一选一：选中即按该值重新拉取。
fn filter_radio(
    active: Signal<SharedString>,
    value: &'static str,
    label: String,
    on_select: impl Fn(&'static str) + Copy + 'static,
) -> impl IntoElement {
    let selected = move || active.with(|v| v.as_ref() == value);
    radio()
        .checked(selected)
        .on_change(move |checked: &bool| {
            if *checked {
                on_select(value);
            }
        })
        .h(px(26.0))
        .px(px(9.0))
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(move || {
            if selected() {
                theme().primary.opacity(0.12)
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .child(text(label).text_size(px(11.5)).text_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().foreground
            }
        }))
}

pub(super) fn findings_view(
    fs: FindingsState,
    write_disabled: impl Fn() -> bool + Copy + 'static,
) -> View {
    let status_chips = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(td_muted(t!("firewall.finding_filter_status")))
        .child(
            radio_group()
                .accessibility_label(t!("firewall.finding_filter_status"))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(
                    [
                        ("", t!("firewall.finding_filter_all")),
                        ("open", t!("firewall.finding_status_open")),
                        ("verified", t!("firewall.finding_status_verified")),
                        ("fixed", t!("firewall.finding_status_fixed")),
                        (
                            "cannot_confirm",
                            t!("firewall.finding_status_cannot_confirm"),
                        ),
                        ("ignored", t!("firewall.finding_status_ignored")),
                    ]
                    .into_iter()
                    .map(|(key, label)| {
                        filter_radio(fs.status_filter, key, label, move |key| {
                            fs.set_status_filter(key)
                        })
                    }),
                ),
        );
    let severity_chips = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(td_muted(t!("firewall.finding_filter_severity")))
        .child(
            radio_group()
                .accessibility_label(t!("firewall.finding_filter_severity"))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(
                    [
                        ("", t!("firewall.finding_filter_all")),
                        ("critical", t!("firewall.scan_severity_critical")),
                        ("high", t!("firewall.scan_severity_high")),
                        ("medium", t!("firewall.scan_severity_medium")),
                        ("low", t!("firewall.scan_severity_low")),
                        ("info", t!("firewall.scan_severity_info")),
                    ]
                    .into_iter()
                    .map(|(key, label)| {
                        filter_radio(fs.severity_filter, key, label, move |key| {
                            fs.set_severity_filter(key)
                        })
                    }),
                ),
        );

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            dynamic(move || summary_badges(fs)),
            action_group()
                .child(button_secondary_state(
                    t!("firewall.finding_refresh"),
                    move || fs.loading.get(),
                    move || fs.load(),
                ))
                .child(button_secondary_state(
                    t!("firewall.finding_export"),
                    || false,
                    move || open_url(&export_findings_url()),
                )),
        ))
        .child(inline_alert(t!("firewall.finding_hint"), || Tone::Info))
        .child(dynamic(move || fs.error.get().map(error_state)))
        .child(dynamic(move || {
            fs.notice
                .get()
                .map(|msg| inline_alert(msg, || Tone::Success))
        }))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .child(status_chips)
                .child(severity_chips),
        )
        .child(
            table_panel().child(
                scroll()
                    .horizontal()
                    .w_full()
                    .min_w(px(0.0))
                    .child(dynamic(move || findings_table(fs, write_disabled))),
            ),
        )
}

fn summary_badges(fs: FindingsState) -> View {
    let (total, verified, open, fixed) = fs.items.with(|data| {
        let Some(data) = data.as_ref() else {
            return (0, 0, 0, 0);
        };
        let total = data.items.len();
        let verified = data.items.iter().filter(|f| f.status == "verified").count();
        let open = data.items.iter().filter(|f| f.status == "open").count();
        let fixed = data.items.iter().filter(|f| f.status == "fixed").count();
        (total, verified, open, fixed)
    });
    view().child(
        chip_group()
            .child(status_badge(
                t!("firewall.finding_summary_total", count = total),
                || Tone::Info,
            ))
            .child(status_badge(
                t!("firewall.finding_summary_verified", count = verified),
                || Tone::Danger,
            ))
            .child(status_badge(
                t!("firewall.finding_summary_open", count = open),
                || Tone::Warning,
            ))
            .child(status_badge(
                t!("firewall.finding_summary_fixed", count = fixed),
                || Tone::Success,
            )),
    )
}

fn findings_header() -> AnyElement {
    table_header()
        .w_full()
        .min_w(px(0.0))
        .h(px(34.0))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            table_head()
                .w(px(72.0))
                .flex_none()
                .child(th(t!("firewall.finding_col_severity"))),
        )
        .child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(th(t!("firewall.finding_col_title"))),
        )
        .child(
            table_head()
                .w(px(92.0))
                .flex_none()
                .child(th(t!("firewall.finding_col_poe"))),
        )
        .child(
            table_head()
                .w(px(92.0))
                .flex_none()
                .child(th(t!("firewall.finding_col_status"))),
        )
        .child(
            table_head()
                .w(px(72.0))
                .flex_none()
                .child(th(t!("firewall.finding_col_retests"))),
        )
        .child(
            table_head()
                .w(px(132.0))
                .flex_none()
                .child(th(t!("firewall.finding_col_latest_retest"))),
        )
        .child(
            table_head()
                .w(px(136.0))
                .flex_none()
                .justify_end()
                .child(th(t!("firewall.finding_col_actions"))),
        )
        .into_element()
}

fn findings_table(
    fs: FindingsState,
    write_disabled: impl Fn() -> bool + Copy + 'static,
) -> AnyElement {
    if fs.loading.get() && fs.items.with(Option::is_none) {
        return loading_state(t!("firewall.loading")).into_element();
    }
    let Some(data) = fs.items.get() else {
        if fs.error.with(Option::is_some) {
            return view()
                .py(px(12.0))
                .items_center()
                .child(button_secondary_state(
                    t!("common.refresh"),
                    move || fs.loading.get(),
                    move || fs.load(),
                ))
                .into_element();
        }
        return empty_state(
            t!("firewall.finding_empty"),
            Some(t!("firewall.finding_empty_desc")),
            None,
        )
        .into_element();
    };
    let st = fs.status_filter.get();
    let sev = fs.severity_filter.get();
    let filtered = filter_findings(&data.items, st.as_ref(), sev.as_ref());
    if filtered.is_empty() {
        if !st.is_empty() || !sev.is_empty() {
            return empty_state(
                t!("infra3_finding_filter_empty_title"),
                Some(t!("infra3_finding_filter_empty_desc")),
                Some(
                    button_secondary_state(
                        t!("infra3_finding_clear_filter"),
                        || false,
                        move || fs.clear_filters(),
                    )
                    .into_element(),
                ),
            )
            .into_element();
        }
        return empty_state(
            t!("firewall.finding_empty"),
            Some(t!("firewall.finding_empty_desc")),
            None,
        )
        .into_element();
    }
    let narrow = window().width.0 < 760.0;
    table()
        .accessibility_label(t!("firewall.security_subtab_findings"))
        .w_full()
        .min_w(px(740.0))
        .flex_col()
        .child(when(move || !narrow, findings_header))
        .child(
            table_body().w_full().min_w(px(0.0)).flex_col().children(
                filtered
                    .into_iter()
                    .map(|item| finding_row(fs, item, narrow, write_disabled)),
            ),
        )
        .into_element()
}

fn finding_row(
    fs: FindingsState,
    finding: &SecurityFinding,
    narrow: bool,
    write_disabled: impl Fn() -> bool + Copy + 'static,
) -> AnyElement {
    let (sev_label, sev_tone) = severity_badge(&finding.severity);
    let (poe_label, poe_tone) = poe_badge(&finding.poe);
    let (st_label, st_tone) = finding_status_badge(&finding.status);
    let id = finding.id;
    let retest_count = finding.retest_count.to_string();
    let latest_view = match &finding.latest_retest {
        Some(latest) => {
            let (out_label, out_tone) = outcome_badge(&latest.outcome);
            status_badge(out_label, move || out_tone)
        }
        None => status_badge(t!("firewall.finding_retest_none"), || Tone::Muted),
    };
    let detail_item = finding.clone();
    let actions = action_group()
        .child(button_secondary_state(
            t!("firewall.finding_detail_btn"),
            || false,
            move || fs.open_detail(&detail_item),
        ))
        .child(button_secondary_state(
            move || {
                if fs.retesting_id.get() == Some(id) {
                    t!("firewall.finding_retesting")
                } else {
                    t!("firewall.finding_retest_btn")
                }
            },
            move || write_disabled() || fs.retesting_id.get().is_some(),
            move || fs.retest(id),
        ));
    let title = finding.title.clone();
    let code = finding.code.clone();

    if narrow {
        let meta = format!(
            "{code} · {} {retest_count}",
            t!("firewall.finding_col_retests")
        );
        return table_row()
            .flex_wrap()
            .min_h(px(44.0))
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
                    .min_w(px(160.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        action_group()
                            .child(status_badge(sev_label, move || sev_tone))
                            .child(status_badge(st_label, move || st_tone))
                            .child(status_badge(poe_label, move || poe_tone)),
                    )
                    .child(with_tip(td(title.clone()), title.clone()))
                    .child(with_tip(td_muted(meta.clone()), meta))
                    .child(action_group().child(latest_view)),
            )
            .child(actions)
            .into_element();
    }

    table_row()
        .min_h(px(44.0))
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(move || theme().border)
        .hover(move |s| s.bg(move || theme().accent.opacity(0.45)))
        .child(
            table_cell()
                .w(px(72.0))
                .flex_none()
                .child(status_badge(sev_label, move || sev_tone)),
        )
        .child(
            table_cell()
                .flex_1()
                .min_w(px(0.0))
                .child(with_tip(td(title.clone()), title))
                .child(with_tip(td_muted(code.clone()), code)),
        )
        .child(
            table_cell()
                .w(px(92.0))
                .flex_none()
                .child(status_badge(poe_label, move || poe_tone)),
        )
        .child(
            table_cell()
                .w(px(92.0))
                .flex_none()
                .child(status_badge(st_label, move || st_tone)),
        )
        .child(
            table_cell()
                .w(px(72.0))
                .flex_none()
                .child(td_muted(retest_count)),
        )
        .child(table_cell().w(px(132.0)).flex_none().child(latest_view))
        .child(
            table_cell()
                .w(px(136.0))
                .flex_none()
                .justify_end()
                .child(actions),
        )
        .into_element()
}

/// 详情弹窗里的一选一状态：选中即写入待提交的状态。
fn edit_status_radio(fs: FindingsState, value: &'static str, label: String) -> impl IntoElement {
    let selected = move || fs.edit_status.with(|v| v.as_ref() == value);
    radio()
        .checked(selected)
        .on_change(move |checked: &bool| {
            if *checked {
                fs.edit_status.set(value.into());
            }
        })
        .h(px(26.0))
        .px(px(9.0))
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(move || {
            if selected() {
                theme().primary.opacity(0.12)
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .child(text(label).text_size(px(11.5)).text_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().foreground
            }
        }))
}

pub(super) fn detail_modal(
    fs: FindingsState,
    write_disabled: impl Fn() -> bool + Copy + 'static,
) -> Option<impl IntoElement> {
    let finding = fs.selected_finding()?;
    let id = finding.id;
    let close = Rc::new(move || fs.close_detail());
    let (sev_label, sev_tone) = severity_badge(&finding.severity);
    let (poe_label, poe_tone) = poe_badge(&finding.poe);
    let (st_label, st_tone) = finding_status_badge(&finding.status);
    let allowed = allowed_next_statuses(&finding.status, &finding.evidence, &finding.poe);
    let evidence_empty = finding.evidence.trim().is_empty();
    let poe_unknown = finding.poe == "unknown";
    let first_seen = format_time(finding.first_seen_at);
    let last_checked = format_time(finding.last_checked_at);

    let evidence_view = if evidence_empty {
        inline_alert(t!("firewall.finding_evidence_empty"), || Tone::Warning)
    } else {
        view()
            .w_full()
            .min_w(px(0.0))
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(move || theme().border)
            .bg(move || theme().background)
            .child(mono_block(finding.evidence.clone()))
    };

    let status_selector = radio_group()
        .accessibility_label(t!("firewall.finding_update_status"))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(
            allowed
                .into_iter()
                .map(|key| edit_status_radio(fs, key, finding_status_badge(key).0)),
        );

    let history_view = if finding.retests.is_empty() {
        view().child(td_muted(t!("firewall.finding_retest_history_empty")))
    } else {
        view()
            .w_full()
            .flex_col()
            .gap(px(6.0))
            .children(finding.retests.iter().map(|r| {
                let (out_label, out_tone) = outcome_badge(&r.outcome);
                let time = format_time(r.created_at);
                let mut meta = action_group()
                    .child(status_badge(out_label, move || out_tone))
                    .child(td_muted(time));
                if let Some(scan_id) = r.scan_id {
                    meta = meta.child(td_muted(t!("firewall.finding_scan_ref", id = scan_id)));
                }
                view()
                    .w_full()
                    .flex_col()
                    .gap(px(4.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .child(meta)
                    .child(mono_block(r.evidence.clone()))
            }))
    };

    let mut body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(
            chip_group()
                .child(status_badge(sev_label, move || sev_tone))
                .child(status_badge(poe_label, move || poe_tone))
                .child(status_badge(st_label, move || st_tone)),
        )
        .child(
            text(finding.title.clone())
                .w_full()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            chip_group()
                .child(copyable(
                    td_mono(format!("#{id}")),
                    t!("infra5_id"),
                    id.to_string(),
                ))
                .child(copyable(
                    td_muted(t!("firewall.finding_code_label", code = finding.code)),
                    t!("infra5_finding_code"),
                    finding.code.clone(),
                ))
                .child(td_muted(t!(
                    "firewall.finding_first_seen",
                    time = first_seen
                )))
                .child(td_muted(t!(
                    "firewall.finding_last_checked",
                    time = last_checked
                ))),
        )
        .child(field_group(
            t!("firewall.finding_evidence_label"),
            evidence_view,
            None,
        ))
        .child(field_group(
            t!("firewall.finding_update_status"),
            status_selector,
            (evidence_empty || poe_unknown).then(|| t!("firewall.finding_verified_guard_hint")),
        ))
        .child(field_group(
            t!("firewall.finding_notes_label"),
            text_field(
                t!("firewall.finding_notes_placeholder"),
                fs.edit_notes,
                move |v| fs.edit_notes.set(v),
            )
            .multiline(true)
            .h(px(96.0))
            .readonly(move || fs.saving.get() || write_disabled()),
            None,
        ))
        .child(dynamic(move || {
            if let Some(error) = fs.detail_error.get() {
                Some(error_state(error))
            } else {
                fs.notice
                    .get()
                    .map(|message| inline_alert(message, || Tone::Success))
            }
        }))
        .child(section(
            t!("firewall.finding_retest_history"),
            None,
            history_view,
        ));
    body = body.flex_col();

    let footer = action_group()
        .w_full()
        .justify_end()
        .child(button_secondary_state(
            t!("common.cancel"),
            move || fs.saving.get() || fs.retesting_id.get().is_some(),
            move || fs.close_detail(),
        ))
        .child(button_secondary_state(
            move || {
                if fs.retesting_id.get() == Some(id) {
                    t!("firewall.finding_retesting")
                } else {
                    t!("firewall.finding_retest_btn")
                }
            },
            move || write_disabled() || fs.saving.get() || fs.retesting_id.get().is_some(),
            move || fs.retest(id),
        ))
        .child(button_primary_state(
            move || {
                if fs.saving.get() {
                    t!("firewall.submitting")
                } else {
                    t!("firewall.finding_save")
                }
            },
            move || write_disabled() || fs.saving.get() || fs.retesting_id.with(Option::is_some),
            move || fs.save_detail(),
        ));

    Some(modal_frame(
        ModalFrame::new(t!("firewall.finding_detail_title"), 640.0, close, body).footer(footer),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_finding(status: &str, severity: &str, poe: &str, evidence: &str) -> SecurityFinding {
        SecurityFinding {
            id: 1,
            code: "ssh_root_login".into(),
            title: "SSH 允许 root 登录".into(),
            severity: severity.into(),
            evidence: evidence.into(),
            poe: poe.into(),
            status: status.into(),
            first_seen_at: 1_700_000_000,
            last_checked_at: 1_700_000_100,
            retest_count: 1,
            notes: String::new(),
            latest_retest: Some(FindingRetest {
                id: 7,
                finding_id: 1,
                outcome: "still_reproducible".into(),
                evidence: "[ssh_root_login] PermitRootLogin=yes".into(),
                scan_id: Some(9),
                created_at: 1_700_000_100,
            }),
            retests: vec![FindingRetest {
                id: 7,
                finding_id: 1,
                outcome: "still_reproducible".into(),
                evidence: "[ssh_root_login] PermitRootLogin=yes".into(),
                scan_id: Some(9),
                created_at: 1_700_000_100,
            }],
        }
    }

    #[test]
    fn query_path_and_export_url_encode_filters() {
        assert_eq!(findings_query_path("", ""), "/api/v1/security/findings");
        assert_eq!(
            findings_query_path("verified", ""),
            "/api/v1/security/findings?status=verified"
        );
        assert_eq!(
            findings_query_path("", "high"),
            "/api/v1/security/findings?severity=high"
        );
        assert_eq!(
            findings_query_path("open", "critical"),
            "/api/v1/security/findings?status=open&severity=critical"
        );
        assert!(export_findings_url().ends_with("/api/v1/security/findings/export"));
    }

    #[test]
    fn status_transitions_enforce_evidence_and_lifecycle_rules() {
        crate::with_page_owner(|| {
            assert!(!allowed_next_statuses("open", "", "unknown").contains(&"verified"));
            assert!(!allowed_next_statuses("open", "ev", "unknown").contains(&"verified"));
            assert!(allowed_next_statuses("open", "ev", "inferred").contains(&"verified"));
            assert!(!allowed_next_statuses("open", "ev", "direct").contains(&"fixed"));
            assert!(allowed_next_statuses("verified", "ev", "direct").contains(&"fixed"));

            assert!(validate_update_payload("open", "verified", "", "", "unknown").is_err());
            assert!(validate_update_payload("open", "fixed", "", "ev", "direct").is_err());
            assert!(
                validate_update_payload("open", "ignored", "ok\x00bad", "ev", "direct").is_err()
            );
            assert!(
                validate_update_payload("open", "ignored", &"a".repeat(2001), "ev", "direct")
                    .is_err()
            );
            assert_eq!(
                validate_update_payload("open", "verified", " 确认无误 ", "ev", "direct").unwrap(),
                json!({"status": "verified", "notes": "确认无误"})
            );
        });
    }

    #[test]
    fn filter_and_badges_match_expected_labels() {
        crate::with_page_owner(|| {
            let items = vec![
                sample_finding("verified", "high", "direct", "[c] PermitRootLogin=yes"),
                sample_finding("open", "medium", "inferred", "[c] 推断"),
                sample_finding("fixed", "low", "unknown", ""),
            ];
            assert_eq!(filter_findings(&items, "", "").len(), 3);
            assert_eq!(filter_findings(&items, "verified", "").len(), 1);
            assert_eq!(filter_findings(&items, "", "medium").len(), 1);
            assert_eq!(filter_findings(&items, "fixed", "high").len(), 0);
            assert!(matches!(poe_badge("direct").1, Tone::Success));
            assert!(matches!(poe_badge("inferred").1, Tone::Warning));
            assert!(matches!(poe_badge("unknown").1, Tone::Muted));
            assert!(matches!(
                outcome_badge("still_reproducible").1,
                Tone::Danger
            ));
            assert!(matches!(outcome_badge("fixed").1, Tone::Success));
            assert!(matches!(outcome_badge("cannot_confirm").1, Tone::Warning));
        });
    }
}
