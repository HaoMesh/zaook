//! Docker Compose 项目管理与配置编辑 / Diff 预览 / 备份回滚弹窗。

use std::cell::Cell;
use std::rc::Rc;

use nsh_base::{DiffLayout, DiffView, DiffViewApi, diff_view, editor, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use super::*;
use crate::monitor::fmt_bytes;
use crate::ui::{
    Tone, button_danger, button_primary_state, button_secondary, button_secondary_state, card,
    field_group, filter_chip, inline_alert, status_badge, text_field,
};

// ---------------------------------------------------------------------------
// Compose 文件 / Diff / 备份 API 数据结构
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
struct ComposeFileData {
    #[serde(default)]
    path: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    #[allow(dead_code)]
    mtime: crate::ApiTime,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct ComposeDiffLine {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    old_line: Option<u32>,
    #[serde(default)]
    new_line: Option<u32>,
    #[serde(default)]
    text: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct ComposeDiffData {
    #[serde(default)]
    changed: bool,
    #[serde(default)]
    added: u32,
    #[serde(default)]
    removed: u32,
    #[serde(default)]
    lines: Vec<ComposeDiffLine>,
}

/// 显示用 unified patch，只在回包通过格式检查时生成一次。
#[derive(Clone, Debug, PartialEq)]
struct ComposeDiffPatch {
    patch: String,
    added: u32,
    removed: u32,
    hunks: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum DiffPreview {
    Empty,
    Patch(ComposeDiffPatch),
    Invalid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffLineKind {
    Add,
    Del,
    Context,
}

fn parse_diff_kind(kind: &str) -> Option<DiffLineKind> {
    match kind {
        "add" => Some(DiffLineKind::Add),
        "del" => Some(DiffLineKind::Del),
        "context" | "ctx" | "" | " " => Some(DiffLineKind::Context),
        _ => None,
    }
}

/// 稳定且安全的补丁文件头显示名：换行、制表符、引号和反斜杠都不能被误读为补丁头。
fn diff_display_name(path: &str) -> String {
    let cleaned: String = path
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = cleaned.trim();
    if name.is_empty() || name == "/dev/null" || name.starts_with("/dev/null ") {
        "compose.yaml".to_owned()
    } else {
        name.to_owned()
    }
}

fn push_diff_hunk(
    out: &mut String,
    body: &mut String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    hunks: &mut usize,
) {
    if old_count == 0 && new_count == 0 {
        body.clear();
        return;
    }
    // patch 约定：零侧长度时起始行是变更前的行号（0 基，即该侧已有行数）。
    let old_header = if old_count == 0 {
        old_start.saturating_sub(1)
    } else {
        old_start
    };
    let new_header = if new_count == 0 {
        new_start.saturating_sub(1)
    } else {
        new_start
    };
    out.push_str(&format!(
        "@@ -{old_header},{old_count} +{new_header},{new_count} @@\n"
    ));
    out.push_str(body);
    body.clear();
    *hunks += 1;
}

/// 把服务端 `ComposeDiffLine` 转成 `DiffView` 可解析的 unified patch。
/// 未知 kind、缺少/反向编号、两侧跳行数不一致或行内换行都视为无法准确表示。
fn compose_diff_to_patch(data: &ComposeDiffData, path: &str) -> Result<ComposeDiffPatch, ()> {
    if !data.changed {
        return Ok(ComposeDiffPatch {
            patch: String::new(),
            added: 0,
            removed: 0,
            hunks: 0,
        });
    }
    let mut out = String::new();
    let name = diff_display_name(path);
    out.push_str("--- ");
    out.push_str(&name);
    out.push('\n');
    out.push_str("+++ ");
    out.push_str(&name);
    out.push('\n');

    let mut next_old: u32 = 1;
    let mut next_new: u32 = 1;
    let mut hunk_old_start = next_old;
    let mut hunk_new_start = next_new;
    let mut body = String::new();
    let mut old_count: u32 = 0;
    let mut new_count: u32 = 0;
    let mut added = 0u32;
    let mut removed = 0u32;
    let mut hunks = 0usize;

    for line in &data.lines {
        if line.text.contains('\n') {
            return Err(());
        }
        let kind = parse_diff_kind(&line.kind).ok_or(())?;
        let (old_no, new_no): (Option<u32>, Option<u32>) = match kind {
            DiffLineKind::Add => {
                if line.old_line.is_some() {
                    return Err(());
                }
                (None, Some(line.new_line.ok_or(())?))
            }
            DiffLineKind::Del => {
                if line.new_line.is_some() {
                    return Err(());
                }
                (Some(line.old_line.ok_or(())?), None)
            }
            DiffLineKind::Context => (
                Some(line.old_line.ok_or(())?),
                Some(line.new_line.ok_or(())?),
            ),
        };
        let old_delta = match old_no {
            Some(no) => no.checked_sub(next_old).ok_or(())?,
            None => 0,
        };
        let new_delta = match new_no {
            Some(no) => no.checked_sub(next_new).ok_or(())?,
            None => 0,
        };
        if old_delta != new_delta {
            return Err(());
        }
        let gap = old_delta;
        if gap > 0 {
            push_diff_hunk(
                &mut out,
                &mut body,
                hunk_old_start,
                old_count,
                hunk_new_start,
                new_count,
                &mut hunks,
            );
            old_count = 0;
            new_count = 0;
            next_old = next_old.checked_add(gap).ok_or(())?;
            next_new = next_new.checked_add(gap).ok_or(())?;
            hunk_old_start = next_old;
            hunk_new_start = next_new;
        } else if old_count == 0 && new_count == 0 {
            hunk_old_start = next_old;
            hunk_new_start = next_new;
        }
        let marker = match kind {
            DiffLineKind::Add => {
                if new_no != Some(next_new) {
                    return Err(());
                }
                next_new = next_new.checked_add(1).ok_or(())?;
                new_count += 1;
                added += 1;
                '+'
            }
            DiffLineKind::Del => {
                if old_no != Some(next_old) {
                    return Err(());
                }
                next_old = next_old.checked_add(1).ok_or(())?;
                old_count += 1;
                removed += 1;
                '-'
            }
            DiffLineKind::Context => {
                if old_no != Some(next_old) || new_no != Some(next_new) {
                    return Err(());
                }
                next_old = next_old.checked_add(1).ok_or(())?;
                next_new = next_new.checked_add(1).ok_or(())?;
                old_count += 1;
                new_count += 1;
                ' '
            }
        };
        body.push(marker);
        body.push_str(&line.text);
        body.push('\n');
    }
    push_diff_hunk(
        &mut out,
        &mut body,
        hunk_old_start,
        old_count,
        hunk_new_start,
        new_count,
        &mut hunks,
    );
    if added == 0 && removed == 0 {
        return Err(());
    }
    Ok(ComposeDiffPatch {
        patch: out,
        added,
        removed,
        hunks,
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ComposeSaveResult {
    #[serde(default)]
    #[allow(dead_code)]
    path: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    backup: String,
    #[serde(default)]
    #[allow(dead_code)]
    added: u32,
    #[serde(default)]
    #[allow(dead_code)]
    removed: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ComposeRollbackResult {
    #[serde(default)]
    #[allow(dead_code)]
    path: String,
    #[serde(default)]
    #[allow(dead_code)]
    sha256: String,
    #[serde(default)]
    restored_from: String,
    #[serde(default)]
    #[allow(dead_code)]
    pre_rollback_backup: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct ComposeBackupItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    mtime: crate::ApiTime,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ComposeBackupsData {
    #[serde(default)]
    items: Vec<ComposeBackupItem>,
}

// ---------------------------------------------------------------------------
// 编辑器状态
// ---------------------------------------------------------------------------

struct EditorInner {
    owner: Owner,
    generation: Cell<u64>,
    opened: Signal<bool>,
    project: Signal<SharedString>,
    config_files: Signal<Vec<String>>,
    current_path: Signal<String>,
    original: Signal<SharedString>,
    draft: Signal<SharedString>,
    sha256: Signal<String>,
    size: Signal<u64>,
    loading: Signal<bool>,
    saving: Signal<bool>,
    conflict: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    diff_gen: Cell<u64>,
    diff_open: Signal<bool>,
    diff_loading: Signal<bool>,
    diff_data: Signal<Option<DiffPreview>>,
    diff_width: Signal<f32>,
    backups_open: Signal<bool>,
    backups_loading: Signal<bool>,
    backups: Signal<Vec<ComposeBackupItem>>,
    discard_confirm: Signal<bool>,
    pending_switch_path: Signal<Option<String>>,
}

#[derive(Clone)]
pub(super) struct ComposeEditorState {
    inner: Rc<EditorInner>,
}

impl ComposeEditorState {
    pub(super) fn new(owner: Owner) -> Self {
        let state = Self {
            inner: Rc::new(EditorInner {
                owner,
                generation: Cell::new(0),
                opened: signal(false),
                project: signal(SharedString::from("")),
                config_files: signal(Vec::new()),
                current_path: signal(String::new()),
                original: signal(SharedString::from("")),
                draft: signal(SharedString::from("")),
                sha256: signal(String::new()),
                size: signal(0),
                loading: signal(false),
                saving: signal(false),
                conflict: signal(false),
                error: signal(None),
                notice: signal(None),
                diff_gen: Cell::new(0),
                diff_open: signal(false),
                diff_loading: signal(false),
                diff_data: signal(None),
                diff_width: signal(0.0),
                backups_open: signal(false),
                backups_loading: signal(false),
                backups: signal(Vec::new()),
                discard_confirm: signal(false),
                pending_switch_path: signal(None),
            }),
        };
        crate::command_ui::bridge_plain(state.inner.notice, Tone::Success);
        state
    }

    pub(super) fn is_open(&self) -> bool {
        self.inner.opened.get()
    }

    fn is_dirty(&self) -> bool {
        self.inner.draft.get() != self.inner.original.get()
    }

    fn is_dirty_untracked(&self) -> bool {
        self.inner.draft.get_untracked() != self.inner.original.get_untracked()
    }

    /// 换稿、换文件、隐藏或关闭预览时作废旧回包，要求重新点按钮复查。
    fn invalidate_diff(&self) {
        let i = &self.inner;
        i.diff_gen.set(i.diff_gen.get().wrapping_add(1));
        i.diff_open.set(false);
        i.diff_loading.set(false);
        i.diff_data.set(None);
    }

    pub(super) fn open(&self, project: String, config_files: Vec<String>) {
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.project.set(SharedString::from(project));
        i.config_files.set(config_files.clone());
        i.current_path.set(String::new());
        i.original.set(SharedString::from(""));
        i.draft.set(SharedString::from(""));
        i.sha256.set(String::new());
        i.size.set(0);
        i.conflict.set(false);
        i.error.set(None);
        i.notice.set(None);
        self.invalidate_diff();
        i.backups_open.set(false);
        i.backups.set(Vec::new());
        i.discard_confirm.set(false);
        i.pending_switch_path.set(None);
        i.opened.set(true);

        if let Some(first) = config_files.first().cloned() {
            self.load_file(first);
        }
    }

    fn close_now(&self) {
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.opened.set(false);
        i.discard_confirm.set(false);
        i.pending_switch_path.set(None);
        self.invalidate_diff();
        i.backups_open.set(false);
        i.conflict.set(false);
        i.error.set(None);
        i.notice.set(None);
    }

    fn request_close(&self) {
        if self.inner.saving.get_untracked() {
            return;
        }
        if self.is_dirty_untracked() {
            self.inner.pending_switch_path.set(None);
            self.inner.discard_confirm.set(true);
        } else {
            self.close_now();
        }
    }

    fn request_switch_file(&self, path: String) {
        if self.inner.saving.get_untracked() || self.inner.loading.get_untracked() {
            return;
        }
        if self.inner.current_path.get_untracked() == path {
            return;
        }
        if self.is_dirty_untracked() {
            self.inner.pending_switch_path.set(Some(path));
            self.inner.discard_confirm.set(true);
        } else {
            self.load_file(path);
        }
    }

    fn confirm_discard(&self) {
        let pending = self.inner.pending_switch_path.get_untracked();
        self.inner.discard_confirm.set(false);
        self.inner.pending_switch_path.set(None);
        if let Some(path) = pending {
            self.load_file(path);
        } else {
            self.close_now();
        }
    }

    fn load_file(&self, path: String) {
        let i = &self.inner;
        let next_gen = i.generation.get().wrapping_add(1);
        i.generation.set(next_gen);
        i.current_path.set(path.clone());
        i.loading.set(true);
        i.conflict.set(false);
        i.error.set(None);
        i.notice.set(None);
        self.invalidate_diff();
        i.backups_open.set(false);
        i.backups.set(Vec::new());
        i.discard_confirm.set(false);
        i.pending_switch_path.set(None);

        let ed = self.clone();
        let endpoint = format!("compose/file?path={}", encode_segment(&path));
        crate::spawn_root(i.owner, async move {
            let res = api_req::<ComposeFileData>("GET", &endpoint, None).await;
            if ed.inner.generation.get() != next_gen || !ed.inner.opened.get_untracked() {
                return;
            }
            ed.inner.loading.set(false);
            match res {
                Ok(data) => {
                    let content = SharedString::from(data.content);
                    if !data.path.is_empty() {
                        ed.inner.current_path.set(data.path);
                    }
                    ed.inner.original.set(content.clone());
                    ed.inner.draft.set(content);
                    ed.inner.sha256.set(data.sha256);
                    ed.inner.size.set(data.size);
                    ed.inner.conflict.set(false);
                    ed.inner.error.set(None);
                }
                Err(e) => {
                    ed.inner.error.set(Some(SharedString::from(e.message)));
                }
            }
        });
    }

    fn toggle_diff(&self) {
        let i = &self.inner;
        if i.diff_open.get_untracked() {
            self.invalidate_diff();
            return;
        }
        let path = i.current_path.get_untracked();
        if path.is_empty() {
            return;
        }
        i.backups_open.set(false);
        i.diff_open.set(true);
        i.diff_loading.set(true);
        i.diff_data.set(None);
        i.error.set(None);
        let preview_gen = i.diff_gen.get().wrapping_add(1);
        i.diff_gen.set(preview_gen);
        let generation = i.generation.get();
        let content = i.draft.get_untracked();
        let body = json!({ "path": path.clone(), "content": content.as_ref() });
        let ed = self.clone();
        crate::spawn_root(i.owner, async move {
            let res = api_req::<ComposeDiffData>("POST", "compose/diff", Some(&body)).await;
            if ed.inner.diff_gen.get() != preview_gen
                || ed.inner.generation.get() != generation
                || !ed.inner.diff_open.get_untracked()
                || !ed.inner.opened.get_untracked()
                || ed.inner.current_path.get_untracked() != path
            {
                return;
            }
            ed.inner.diff_loading.set(false);
            match res {
                Ok(data) => {
                    if !data.changed {
                        ed.inner.diff_data.set(Some(DiffPreview::Empty));
                    } else {
                        match compose_diff_to_patch(&data, &path) {
                            Ok(patch) => ed.inner.diff_data.set(Some(DiffPreview::Patch(patch))),
                            Err(()) => ed.inner.diff_data.set(Some(DiffPreview::Invalid)),
                        }
                    }
                }
                Err(e) => {
                    ed.invalidate_diff();
                    ed.inner.error.set(Some(SharedString::from(e.message)));
                }
            }
        });
    }

    fn load_backups(&self) {
        let i = &self.inner;
        let path = i.current_path.get_untracked();
        if path.is_empty() {
            return;
        }
        i.backups_loading.set(true);
        i.error.set(None);
        let generation = i.generation.get();
        let endpoint = format!("compose/backups?path={}", encode_segment(&path));
        let ed = self.clone();
        crate::spawn_root(i.owner, async move {
            let res = api_req::<ComposeBackupsData>("GET", &endpoint, None).await;
            if ed.inner.generation.get() != generation || !ed.inner.opened.get_untracked() {
                return;
            }
            ed.inner.backups_loading.set(false);
            match res {
                Ok(data) => ed.inner.backups.set(data.items),
                Err(e) => ed.inner.error.set(Some(SharedString::from(e.message))),
            }
        });
    }

    fn toggle_backups(&self) {
        let i = &self.inner;
        if i.backups_open.get_untracked() {
            i.backups_open.set(false);
            return;
        }
        self.invalidate_diff();
        i.backups_open.set(true);
        self.load_backups();
    }

    fn save(&self) {
        let i = &self.inner;
        if i.saving.get_untracked() || i.loading.get_untracked() {
            return;
        }
        let path = i.current_path.get_untracked();
        if path.is_empty() {
            return;
        }
        let draft = i.draft.get_untracked();
        if draft == i.original.get_untracked() {
            i.error.set(None);
            i.notice
                .set(Some(SharedString::from(t!("docker_ui.editor_no_changes"))));
            return;
        }
        i.saving.set(true);
        i.conflict.set(false);
        i.error.set(None);
        i.notice.set(None);
        let expected_sha256 = i.sha256.get_untracked();
        let generation = i.generation.get();
        let body = json!({
            "path": path,
            "content": draft.as_ref(),
            "expected_sha256": expected_sha256,
        });
        let ed = self.clone();
        crate::spawn_root(i.owner, async move {
            let res = api_req::<ComposeSaveResult>("PUT", "compose/file", Some(&body)).await;
            if ed.inner.generation.get() != generation || !ed.inner.opened.get_untracked() {
                return;
            }
            ed.inner.saving.set(false);
            match res {
                Ok(saved) => {
                    ed.inner.sha256.set(saved.sha256);
                    ed.inner.size.set(draft.len() as u64);
                    ed.inner.original.set(draft);
                    ed.inner.conflict.set(false);
                    ed.inner.error.set(None);
                    ed.invalidate_diff();
                    let backup_name = if saved.backup.trim().is_empty() {
                        t!("common.unknown")
                    } else {
                        saved.backup
                    };
                    ed.inner.notice.set(Some(SharedString::from(t!(
                        "docker_ui.editor_saved_ok",
                        backup = backup_name
                    ))));
                    if ed.inner.backups_open.get_untracked() {
                        ed.load_backups();
                    }
                }
                Err(e) => {
                    if e.status == 409 || e.code == "sha256_conflict" {
                        ed.inner.conflict.set(true);
                        ed.inner
                            .error
                            .set(Some(SharedString::from(t!("docker_ui.editor_conflict"))));
                    } else {
                        // 400 compose_validate_failed 等：原样保留 stderr，不丢弃草稿
                        ed.inner.error.set(Some(SharedString::from(e.message)));
                    }
                }
            }
        });
    }

    pub(super) fn execute_rollback(&self, state: DockerState, path: String, backup: String) {
        let i = &self.inner;
        if i.saving.get_untracked() || i.loading.get_untracked() {
            return;
        }
        state.busy.set(true);
        i.saving.set(true);
        i.error.set(None);
        i.notice.set(None);
        let generation = i.generation.get();
        let body = json!({ "path": path.clone(), "backup": backup.clone() });
        let ed = self.clone();
        crate::spawn_root(i.owner, async move {
            let res =
                api_req::<ComposeRollbackResult>("POST", "compose/rollback", Some(&body)).await;
            if !state.alive.get() {
                return;
            }
            if ed.inner.generation.get() != generation || !ed.inner.opened.get_untracked() {
                state.busy.set(false);
                return;
            }
            match res {
                Ok(rb) => {
                    let restored = if rb.restored_from.trim().is_empty() {
                        backup
                    } else {
                        rb.restored_from
                    };
                    let endpoint = format!("compose/file?path={}", encode_segment(&path));
                    let file = api_req::<ComposeFileData>("GET", &endpoint, None).await;
                    if !state.alive.get() {
                        return;
                    }
                    state.confirm.set(None);
                    ed.inner.notice.set(Some(SharedString::from(t!(
                        "docker_ui.editor_rollback_ok",
                        backup = restored
                    ))));
                    match file {
                        Ok(file) => {
                            let content = SharedString::from(file.content);
                            ed.inner.original.set(content.clone());
                            ed.inner.draft.set(content);
                            ed.inner.sha256.set(file.sha256);
                            ed.inner.size.set(file.size);
                            ed.inner.conflict.set(false);
                            ed.invalidate_diff();
                            if ed.inner.backups_open.get_untracked() {
                                ed.load_backups();
                            }
                        }
                        Err(e) => ed.inner.error.set(Some(SharedString::from(e.message))),
                    }
                }
                Err(e) => state.confirm_error.set(Some(SharedString::from(e.message))),
            }
            ed.inner.saving.set(false);
            state.busy.set(false);
        });
    }
}

// ---------------------------------------------------------------------------
// Compose 项目列表视图
// ---------------------------------------------------------------------------

pub(super) fn compose_status_tone(status: &str) -> Tone {
    match status.trim().to_ascii_lowercase().as_str() {
        "running" => Tone::Success,
        "partial" => Tone::Warning,
        "stopped" => Tone::Danger,
        _ => Tone::Muted,
    }
}

pub(super) fn compose_status_label(status: &str) -> String {
    match status.trim().to_ascii_lowercase().as_str() {
        "running" => t!("docker_ui.compose_status_running"),
        "partial" => t!("docker_ui.compose_status_partial"),
        "stopped" => t!("docker_ui.compose_status_stopped"),
        other if !other.is_empty() => other.to_owned(),
        _ => t!("common.unknown"),
    }
}

fn project_card(state: DockerState, p: ComposeProject) -> View {
    let busy = state.busy;
    let tone = compose_status_tone(&p.status);
    let badge = compose_status_label(&p.status);
    let is_stopped = p.status.eq_ignore_ascii_case("stopped");
    let has_files = !p.config_files.is_empty();

    let mut actions = view().flex_row().items_center().flex_wrap().gap(px(6.0));

    {
        let st = state.clone();
        let name = p.name.clone();
        actions = actions.child(small_btn(
            t!("docker_ui.btn_start"),
            move || busy.get(),
            move || {
                st.run_compose_action(name.clone(), "up", false);
            },
        ));
    }

    if !is_stopped {
        let disrupt = |action: Disruption| {
            let st = state.clone();
            let project = p.name.clone();
            small_danger_btn(
                action.label(),
                move || busy.get(),
                move || {
                    st.open_confirm(ConfirmModal::ComposeDisruption {
                        project: project.clone(),
                        action: action.clone(),
                    });
                },
            )
        };
        let st_down = state.clone();
        let name_down = p.name.clone();

        actions = actions
            .child(disrupt(Disruption::Restart))
            .child(disrupt(Disruption::Stop))
            .child(small_danger_btn(
                t!("docker_ui.btn_down"),
                move || busy.get(),
                move || {
                    st_down.open_confirm(ConfirmModal::ComposeDown {
                        project: name_down.clone(),
                    });
                },
            ));
    }

    {
        let st_pull = state.clone();
        let name_pull = p.name.clone();
        let st_edit = state.clone();
        let name_edit = p.name.clone();
        let files_edit = p.config_files.clone();
        actions = actions
            .child(small_btn(
                t!("docker_ui.btn_pull"),
                move || busy.get(),
                move || st_pull.run_compose_action(name_pull.clone(), "pull", false),
            ))
            .child(small_btn(
                t!("docker_ui.btn_edit_config"),
                move || !has_files || busy.get(),
                move || st_edit.open_compose_editor(name_edit.clone(), files_edit.clone()),
            ));
    }

    let mut files_col = view().w_full().flex_col().gap(px(2.0)).child(
        text(t!("docker_ui.compose_files"))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground),
    );
    if p.config_files.is_empty() {
        files_col = files_col.child(
            text(t!("common.unknown"))
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        );
    } else {
        for f in &p.config_files {
            files_col = files_col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        text(f.clone())
                            .text_size(px(12.0))
                            .font_family(mono_font)
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .tooltip(text_tooltip(f.clone()))
                            .text_color(move || theme().foreground),
                    )
                    .child(state.copy_resource(t!("files_ui.copy_path"), f.clone())),
            );
        }
    }

    let mut services_row = view()
        .w_full()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .child(
            text(t!("docker_ui.compose_services"))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        );
    if p.services.is_empty() {
        services_row = services_row.child(status_badge(t!("common.unknown"), || Tone::Muted));
    } else {
        for svc in &p.services {
            services_row = services_row.child(status_badge(svc.clone(), || Tone::Info));
        }
    }

    let mut containers_col = view().w_full().flex_col().gap(px(6.0));
    if !p.containers.is_empty() {
        containers_col = containers_col.child(
            text(t!("docker_ui.compose_containers_label"))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        );
        for c in &p.containers {
            let tone = containers::state_tone(&c.state);
            let badge = containers::state_label(&c.state);
            let name = if c.name.trim().is_empty() {
                c.service.clone()
            } else {
                c.name.clone()
            };
            let st_logs = state.clone();
            let cid = c.id.clone();
            let sid: String = c.id.chars().take(12).collect();
            let log_name = name.clone();
            let shown = name.clone();
            containers_col = containers_col.child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(
                        view()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                text(shown)
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground)
                                    .tooltip(text_tooltip(name.clone())),
                            )
                            .child(status_badge(badge, move || tone))
                            .when(!c.service.trim().is_empty(), |row| {
                                row.child(
                                    text(c.service.clone())
                                        .text_size(px(11.0))
                                        .text_color(move || theme().muted_foreground),
                                )
                            }),
                    )
                    .child(small_btn(
                        t!("docker_ui.btn_logs"),
                        || false,
                        move || st_logs.open_logs(cid.clone(), sid.clone(), log_name.clone()),
                    )),
            );
        }
    }

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(16.0))
        .py(px(14.0))
        .gap(px(10.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(10.0))
                .child(
                    view()
                        .min_w(px(0.0))
                        .max_w_full()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            text(p.name.clone())
                                .max_w_full()
                                .truncate()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground)
                                .tooltip(text_tooltip(p.name.clone())),
                        )
                        .child(status_badge(badge, move || tone))
                        .child(status_badge(
                            t!(
                                "docker_ui.compose_containers_count",
                                count = p.containers.len()
                            ),
                            || Tone::Info,
                        )),
                )
                .child(actions),
        )
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(t!("docker_ui.compose_workdir", dir = p.working_dir.clone()))
                        .text_size(px(12.0))
                        .font_family(mono_font)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .tooltip(text_tooltip(p.working_dir.clone()))
                        .text_color(move || theme().muted_foreground),
                )
                .child(state.copy_resource(t!("files_ui.copy_path"), p.working_dir)),
        )
        .child(files_col)
        .child(services_row)
        .child(containers_col)
}

pub(super) fn tab_view(state: DockerState) -> View {
    let projects = state.compose_projects;
    let loaded = state.compose_loaded;
    let loading = state.tab_loading;
    let busy = state.busy;
    let st_refresh = state.clone();
    let st_list = state.clone();
    let st_create = state.clone();
    let status_counts = move || {
        let mut running = 0usize;
        let mut partial = 0usize;
        let mut stopped = 0usize;
        projects.with(|items| {
            for project in items {
                match project.status.trim().to_ascii_lowercase().as_str() {
                    "running" => running += 1,
                    "partial" => partial += 1,
                    "stopped" => stopped += 1,
                    _ => {}
                }
            }
        });
        (running, partial, stopped)
    };

    view()
        .w_full()
        .flex_col()
        .gap(px(12.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(status_badge(
                            move || {
                                format!(
                                    "{} {}",
                                    t!("docker_ui.compose_status_running"),
                                    status_counts().0
                                )
                            },
                            move || {
                                if status_counts().0 > 0 {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                format!(
                                    "{} {}",
                                    t!("docker_ui.compose_status_partial"),
                                    status_counts().1
                                )
                            },
                            move || {
                                if status_counts().1 > 0 {
                                    Tone::Warning
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                format!(
                                    "{} {}",
                                    t!("docker_ui.compose_status_stopped"),
                                    status_counts().2
                                )
                            },
                            move || {
                                if status_counts().2 > 0 {
                                    Tone::Danger
                                } else {
                                    Tone::Muted
                                }
                            },
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(small_btn(
                            t!("docker_ui.compose_create"),
                            move || busy.get(),
                            {
                                let st = st_create.clone();
                                move || st.open_create_compose()
                            },
                        ))
                        .child(small_btn(
                            t!("docker_ui.refresh"),
                            move || loading.get() || busy.get(),
                            move || st_refresh.load_tab(DockerTab::Compose, false),
                        )),
                ),
        )
        .child(dynamic(move || {
            let list = projects.get();
            if !loaded.get() && loading.get() {
                return crate::ui_layout::loading_state(t!("docker_ui.loading")).into_element();
            }
            if list.is_empty() {
                let st = st_create.clone();
                return crate::ui_layout::empty_state(
                    t!("docker_ui.compose_empty"),
                    Some(t!("system3_docker_compose_empty").to_string()),
                    Some(
                        crate::ui::button_primary_state(
                            t!("docker_ui.compose_create"),
                            move || busy.get(),
                            move || st.open_create_compose(),
                        )
                        .into_element(),
                    ),
                )
                .into_element();
            }
            let mut col = view().w_full().flex_col().gap(px(12.0));
            for p in list {
                col = col.child(project_card(st_list.clone(), p));
            }
            col.into_element()
        }))
}

// ---------------------------------------------------------------------------
// Compose 配置编辑模态框
// ---------------------------------------------------------------------------

fn file_chip_label(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

fn diff_panel(ed: ComposeEditorState) -> AnyElement {
    let diff_open = ed.inner.diff_open;
    let diff_loading = ed.inner.diff_loading;
    let diff_data = ed.inner.diff_data;
    let diff_width = ed.inner.diff_width;

    when(
        move || diff_open.get(),
        move || {
            let diff_ref = component_ref::<DiffView>();
            let prev_ref = diff_ref;
            let next_ref = diff_ref;
            let nav_keys = KeyOptions {
                when: nsh_core::keymap::When::NotEditing,
                ..Default::default()
            };
            on_key_with("alt+[", nav_keys, move |_| {
                if let Some(api) = prev_ref.api::<DiffViewApi>()
                    && api.stats().hunks > 0
                {
                    let _ = api.previous_hunk();
                }
            });
            on_key_with("alt+]", nav_keys, move |_| {
                if let Some(api) = next_ref.api::<DiffViewApi>()
                    && api.stats().hunks > 0
                {
                    let _ = api.next_hunk();
                }
            });

            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(move || theme().background)
                .border_1()
                .border_color(move || theme().border)
                .on_layout(move |bounds: &Bounds<Points>| {
                    diff_width.set(bounds.size.width.0);
                })
                .child(dynamic(move || {
                    if diff_loading.get() {
                        return text(t!("docker_ui.loading"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                            .into_element();
                    }
                    let Some(preview) = diff_data.get() else {
                        return view().into_element();
                    };
                    let diff = match preview {
                        DiffPreview::Empty => {
                            return text(t!("docker_ui.editor_diff_empty"))
                                .text_size(px(12.0))
                                .text_color(move || theme().muted_foreground)
                                .into_element();
                        }
                        DiffPreview::Invalid => {
                            return inline_alert(t!("docker_ui.editor_diff_invalid"), || {
                                Tone::Danger
                            })
                            .into_element();
                        }
                        DiffPreview::Patch(diff) => diff,
                    };
                    let prev_ref = diff_ref;
                    let next_ref = diff_ref;
                    view()
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(t!(
                                        "docker_ui.editor_diff_stats",
                                        added = diff.added,
                                        removed = diff.removed
                                    ))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(button_secondary(
                                            t!("docker_ui.editor_diff_previous"),
                                            move || {
                                                if let Some(api) = prev_ref.api::<DiffViewApi>()
                                                    && api.stats().hunks > 0
                                                {
                                                    let _ = api.previous_hunk();
                                                }
                                            },
                                        ))
                                        .child(button_secondary(
                                            t!("docker_ui.editor_diff_next"),
                                            move || {
                                                if let Some(api) = next_ref.api::<DiffViewApi>()
                                                    && api.stats().hunks > 0
                                                {
                                                    let _ = api.next_hunk();
                                                }
                                            },
                                        )),
                                ),
                        )
                        .child(
                            diff_view()
                                .component_ref(&diff_ref)
                                .patch(diff.patch)
                                .layout(move || {
                                    if diff_width.get() >= 680.0 {
                                        DiffLayout::Split
                                    } else {
                                        DiffLayout::Unified
                                    }
                                })
                                .line_numbers(true)
                                .w_full()
                                .h(px(240.0))
                                .min_w(px(0.0)),
                        )
                        .into_element()
                }))
        },
    )
    .into_element()
}

fn backups_panel(state: DockerState, ed: ComposeEditorState) -> AnyElement {
    let backups_open = ed.inner.backups_open;
    let backups_loading = ed.inner.backups_loading;
    let backups = ed.inner.backups;
    let current_path = ed.inner.current_path;
    let saving = ed.inner.saving;

    when(
        move || backups_open.get(),
        move || {
            let st_list = state.clone();
            view()
                .w_full()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(move || theme().background)
                .border_1()
                .border_color(move || theme().border)
                .child(dynamic(move || {
                    if backups_loading.get() {
                        return text(t!("docker_ui.loading"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                            .into_element();
                    }
                    let items = backups.get();
                    if items.is_empty() {
                        return text(t!("docker_ui.editor_backups_empty"))
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground)
                            .into_element();
                    }
                    let mut col = view().w_full().flex_col();
                    for item in items {
                        let st_rb = st_list.clone();
                        let bname = item.name.clone();
                        let time_str = item.mtime.format();
                        col = col.child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.0))
                                .py(px(6.0))
                                .border_b_1()
                                .border_color(move || theme().border)
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            text(item.name.clone())
                                                .text_size(px(12.0))
                                                .font_family(mono_font)
                                                .max_w_full()
                                                .truncate()
                                                .text_color(move || theme().foreground)
                                                .tooltip(text_tooltip(item.name.clone())),
                                        )
                                        .child(
                                            text(format!(
                                                "{} · {}",
                                                fmt_bytes(item.size),
                                                time_str
                                            ))
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                        ),
                                )
                                .child(small_btn(
                                    t!("docker_ui.editor_rollback_btn"),
                                    move || saving.get(),
                                    move || {
                                        st_rb.open_confirm(ConfirmModal::ComposeRollback {
                                            path: current_path.get_untracked(),
                                            backup: bname.clone(),
                                        });
                                    },
                                )),
                        );
                    }
                    scroll().w_full().h(px(160.0)).child(col).into_element()
                }))
        },
    )
    .into_element()
}

pub(super) fn editor_overlay(state: DockerState) -> AnyElement {
    let ed = state.editor.clone();
    let opened = ed.inner.opened;

    when(
        move || opened.get(),
        move || {
            let i = &ed.inner;
            let project = i.project;
            let config_files = i.config_files;
            let current_path = i.current_path;
            let draft = i.draft;
            let sha256 = i.sha256;
            let size = i.size;
            let loading = i.loading;
            let saving = i.saving;
            let conflict = i.conflict;
            let error = i.error;
            let diff_open = i.diff_open;
            let backups_open = i.backups_open;
            let discard_confirm = i.discard_confirm;
            let pending_switch_path = i.pending_switch_path;

            let ed_chips = ed.clone();
            let ed_dirty = ed.clone();
            let ed_reload = ed.clone();
            let ed_close_esc = ed.clone();
            let ed_close_btn = ed.clone();
            let ed_discard = ed.clone();
            let ed_diff_btn = ed.clone();
            let ed_bak_btn = ed.clone();
            let ed_save_btn = ed.clone();
            let ed_change = ed.clone();

            let panel = card()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .h(move || px((window().height.0 - 32.0).clamp(360.0, 820.0)))
                .gap(px(10.0))
                // 标题与文件切换芯片
                .child(
                    view()
                        .w_full()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(move || {
                                        t!(
                                            "docker_ui.editor_title",
                                            project = project.get().to_string()
                                        )
                                    })
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().card_foreground)
                                    .tooltip(text_tooltip(
                                        move || {
                                            SharedString::from(t!(
                                                "docker_ui.editor_title",
                                                project = project.get().to_string()
                                            ))
                                        },
                                    )),
                                )
                                .child(when(
                                    move || ed_dirty.is_dirty(),
                                    || status_badge(t!("docker_ui.editor_dirty"), || Tone::Warning),
                                )),
                        )
                        .child(dynamic(move || {
                            let files = config_files.get();
                            let mut row = view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0));
                            for (idx, f) in files.into_iter().enumerate() {
                                let label = file_chip_label(&f);
                                let f_click = f;
                                let ed_c = ed_chips.clone();
                                row = row.child(filter_chip(
                                    label,
                                    move || {
                                        let cur = current_path.get();
                                        config_files
                                            .with(|fs| fs.get(idx).is_some_and(|p| *p == cur))
                                    },
                                    move || ed_c.request_switch_file(f_click.clone()),
                                ));
                            }
                            row.into_element()
                        }))
                        .child(
                            view()
                                .w_full()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    text(move || current_path.get())
                                        .text_size(px(11.0))
                                        .font_family(mono_font)
                                        .max_w_full()
                                        .truncate()
                                        .text_color(move || theme().muted_foreground)
                                        .tooltip(text_tooltip(move || current_path.get())),
                                )
                                .child(
                                    text(move || {
                                        let hash: String =
                                            sha256.with(|s| s.chars().take(12).collect());
                                        let hash_disp = if hash.is_empty() {
                                            t!("common.unknown")
                                        } else {
                                            hash
                                        };
                                        let lines = draft.with(|d| {
                                            if d.is_empty() { 0 } else { d.lines().count() }
                                        });
                                        t!(
                                            "docker_ui.editor_meta",
                                            hash = hash_disp,
                                            size = fmt_bytes(size.get()),
                                            lines = lines
                                        )
                                    })
                                    .text_size(px(11.0))
                                    .font_family(mono_font)
                                    .text_color(move || theme().muted_foreground),
                                ),
                        ),
                )
                // 错误 / 冲突条（编辑区上方）
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        let ed_rl = ed_reload.clone();
                        view()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(view().flex_1().min_w(px(0.0)).overflow_hidden().child(
                                inline_alert(
                                    move || error.get().map(|s| s.to_string()).unwrap_or_default(),
                                    || Tone::Danger,
                                ),
                            ))
                            .child(when(
                                move || conflict.get(),
                                move || {
                                    let ed_rl2 = ed_rl.clone();
                                    button_secondary(t!("docker_ui.editor_reload"), move || {
                                        let p = current_path.get_untracked();
                                        if !p.is_empty() {
                                            ed_rl2.load_file(p);
                                        }
                                    })
                                },
                            ))
                    },
                ))
                // YAML 编辑区
                .child(
                    view()
                        .w_full()
                        .flex_1()
                        .min_h(px(180.0))
                        .overflow_hidden()
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .child(
                            editor()
                                .w_full()
                                .h_full()
                                .language("yaml")
                                .auto_focus(false)
                                .line_numbers(true)
                                .soft_wrap(false)
                                .read_only(move || {
                                    loading.get() || saving.get() || discard_confirm.get()
                                })
                                .value(move || draft.get())
                                .on_change(move |c: &nsh_base::EditorChange| {
                                    draft.set(c.value.clone());
                                    ed_change.invalidate_diff();
                                }),
                        ),
                )
                // 差异预览 & 历史备份面板
                .child(diff_panel(ed.clone()))
                .child(backups_panel(state.clone(), ed.clone()))
                // 底部按钮栏
                .child(
                    when(
                        move || discard_confirm.get(),
                        move || {
                            let ed_d = ed_discard.clone();
                            view()
                                .w_full()
                                .flex_col()
                                .gap(px(8.0))
                                .child(inline_alert(t!("docker_ui.editor_unsaved_warn"), || {
                                    Tone::Warning
                                }))
                                .child(
                                    view()
                                        .w_full()
                                        .flex_row()
                                        .justify_end()
                                        .flex_wrap()
                                        .gap(px(8.0))
                                        .child(button_secondary(
                                            t!("docker_ui.editor_continue_edit"),
                                            move || {
                                                discard_confirm.set(false);
                                                pending_switch_path.set(None);
                                            },
                                        ))
                                        .child(button_danger(
                                            t!("docker_ui.editor_discard_back"),
                                            move || ed_d.confirm_discard(),
                                        )),
                                )
                        },
                    )
                    .otherwise(move || {
                        let ed_c = ed_close_btn.clone();
                        let ed_df = ed_diff_btn.clone();
                        let ed_bk = ed_bak_btn.clone();
                        let ed_sv = ed_save_btn.clone();
                        view()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .child(button_secondary_state(
                                        move || {
                                            if diff_open.get() {
                                                t!("docker_ui.editor_hide_diff")
                                            } else {
                                                t!("docker_ui.editor_diff")
                                            }
                                        },
                                        move || loading.get() || saving.get(),
                                        move || ed_df.toggle_diff(),
                                    ))
                                    .child(button_secondary_state(
                                        move || {
                                            if backups_open.get() {
                                                t!("docker_ui.editor_hide_backups")
                                            } else {
                                                t!("docker_ui.editor_backups")
                                            }
                                        },
                                        move || loading.get() || saving.get(),
                                        move || ed_bk.toggle_backups(),
                                    )),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .child(button_secondary_state(
                                        t!("docker_ui.editor_back"),
                                        move || saving.get(),
                                        move || ed_c.request_close(),
                                    ))
                                    .child(button_primary_state(
                                        move || {
                                            if saving.get() {
                                                t!("docker_ui.editor_saving")
                                            } else {
                                                t!("docker_ui.editor_save")
                                            }
                                        },
                                        move || loading.get() || saving.get(),
                                        move || ed_sv.save(),
                                    )),
                            )
                    }),
                );

            modal(860.0, panel, move || ed_close_esc.request_close())
        },
    )
    .into_element()
}

pub(super) fn create_overlay(state: DockerState) -> impl IntoElement {
    let open = state.create_open;
    let name = state.create_name;
    let dir = state.create_dir;
    let content = state.create_content;
    let error = state.create_error;
    let busy = state.create_busy;

    when(
        move || open.get(),
        move || {
            let st_submit = state.clone();
            let st_cancel_btn = state.clone();
            let st_cancel_esc = state.clone();
            let st_name = state.clone();
            let st_dir = state.clone();
            let st_content = state.clone();
            let on_close: Rc<dyn Fn()> = Rc::new(move || st_cancel_esc.close_create_compose());
            let body = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(10.0))
                .child(field_group(
                    t!("docker_ui.compose_create_name").to_string(),
                    text_field(
                        t!("docker_ui.compose_create_name_ph").to_string(),
                        name,
                        move |v| st_name.create_name.set(v),
                    ),
                    None,
                ))
                .child(field_group(
                    t!("docker_ui.compose_create_dir").to_string(),
                    text_field(
                        t!("docker_ui.compose_create_dir_ph").to_string(),
                        dir,
                        move |v| st_dir.create_dir.set(v),
                    ),
                    None,
                ))
                .child(field_group(
                    t!("docker_ui.compose_create_content").to_string(),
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
                                .language("yaml")
                                .line_numbers(true)
                                .value(move || SharedString::from(content.get()))
                                .on_change(move |c: &nsh_base::EditorChange| {
                                    st_content.create_content.set(c.value.to_string());
                                }),
                        ),
                    None,
                ))
                .child(when(
                    move || busy.get(),
                    || status_badge(t!("system4_processing"), || Tone::Warning),
                ))
                .child(when(
                    move || error.get().is_some(),
                    move || {
                        inline_alert(
                            move || error.get().map(|e| e.to_string()).unwrap_or_default(),
                            || Tone::Danger,
                        )
                    },
                ));
            let footer = view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(button_secondary_state(
                    t!("docker_ui.cancel"),
                    move || busy.get(),
                    move || st_cancel_btn.close_create_compose(),
                ))
                .child(button_primary_state(
                    move || {
                        if busy.get() {
                            t!("system4_processing")
                        } else {
                            t!("docker_ui.compose_create_submit")
                        }
                    },
                    move || busy.get(),
                    move || st_submit.submit_create_compose(),
                ));
            modal_frame(
                ModalFrame::new(t!("docker_ui.compose_create_title"), 640.0, on_close, body)
                    .badge(t!("dlginfra_badge_create"), Tone::Info)
                    .footer(footer),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(
        kind: &str,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: &str,
    ) -> ComposeDiffLine {
        ComposeDiffLine {
            kind: kind.into(),
            old_line,
            new_line,
            text: text.into(),
        }
    }

    fn diff(lines: Vec<ComposeDiffLine>) -> ComposeDiffData {
        let added = lines.iter().filter(|l| l.kind == "add").count() as u32;
        let removed = lines.iter().filter(|l| l.kind == "del").count() as u32;
        ComposeDiffData {
            changed: added + removed > 0,
            added,
            removed,
            lines,
        }
    }

    /// 按 `nsh_base::diff::patch::read_hunk` 的计数约定校验生成的补丁。
    fn hunks_of(patch: &str, name: &str) -> Vec<(u32, u32, u32, u32, Vec<String>)> {
        let lines: Vec<&str> = patch.split('\n').collect();
        assert_eq!(lines.first().copied(), Some(format!("--- {name}").as_str()));
        assert_eq!(lines.get(1).copied(), Some(format!("+++ {name}").as_str()));
        let mut out = Vec::new();
        let mut i = 2;
        while i < lines.len() && !lines[i].is_empty() {
            let header = lines[i];
            let body = header
                .strip_prefix("@@ -")
                .and_then(|s| s.strip_suffix(" @@"))
                .unwrap_or_else(|| panic!("bad hunk header {header:?}"));
            let (old, new) = body.split_once(" +").unwrap();
            let (old_start, old_count) = old.split_once(',').unwrap();
            let (new_start, new_count) = new.split_once(',').unwrap();
            let parsed = (
                old_start.parse::<u32>().unwrap(),
                old_count.parse::<u32>().unwrap(),
                new_start.parse::<u32>().unwrap(),
                new_count.parse::<u32>().unwrap(),
            );
            i += 1;
            let mut body_lines = Vec::new();
            let (mut seen_old, mut seen_new) = (0u32, 0u32);
            while i < lines.len() && !lines[i].is_empty() && !lines[i].starts_with("@@ -") {
                match lines[i].as_bytes().first() {
                    Some(b'+') => seen_new += 1,
                    Some(b'-') => seen_old += 1,
                    Some(b' ') => {
                        seen_old += 1;
                        seen_new += 1;
                    }
                    _ => panic!("unexpected patch line {:?}", lines[i]),
                }
                body_lines.push(lines[i].to_owned());
                i += 1;
            }
            assert_eq!(
                (seen_old, seen_new),
                (parsed.1, parsed.3),
                "hunk count mismatch"
            );
            out.push((parsed.0, parsed.1, parsed.2, parsed.3, body_lines));
        }
        out
    }

    #[test]
    fn single_add_del_and_replace_keep_context() {
        let add = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), "a"),
                line("context", Some(2), Some(2), "b"),
                line("add", None, Some(3), "new"),
                line("context", Some(3), Some(4), "c"),
            ]),
            "docker-compose.yml",
        )
        .unwrap();
        assert_eq!((add.added, add.removed, add.hunks), (1, 0, 1));
        assert_eq!(
            hunks_of(&add.patch, "docker-compose.yml"),
            vec![(
                1,
                3,
                1,
                4,
                vec![" a".into(), " b".into(), "+new".into(), " c".into()]
            )]
        );

        let del = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), "a"),
                line("del", Some(2), None, "b"),
                line("context", Some(3), Some(2), "c"),
            ]),
            "docker-compose.yml",
        )
        .unwrap();
        assert_eq!((del.added, del.removed, del.hunks), (0, 1, 1));
        assert_eq!(
            hunks_of(&del.patch, "docker-compose.yml"),
            vec![(1, 3, 1, 2, vec![" a".into(), "-b".into(), " c".into()])]
        );

        let replace = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), "a"),
                line("del", Some(2), None, "old"),
                line("add", None, Some(2), "new"),
                line("context", Some(3), Some(3), "c"),
            ]),
            "docker-compose.yml",
        )
        .unwrap();
        assert_eq!((replace.added, replace.removed, replace.hunks), (1, 1, 1));
        assert_eq!(
            hunks_of(&replace.patch, "docker-compose.yml"),
            vec![(
                1,
                3,
                1,
                3,
                vec![" a".into(), "-old".into(), "+new".into(), " c".into()]
            )]
        );
    }

    #[test]
    fn non_adjacent_changes_become_separate_hunks() {
        let patch = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), "a"),
                line("del", Some(2), None, "b"),
                line("context", Some(3), Some(2), "c"),
                // 跳过 4 行未变内容：old 4..7、new 3..6
                line("context", Some(8), Some(7), "h"),
                line("add", None, Some(8), "NEW"),
                line("context", Some(9), Some(9), "i"),
            ]),
            "compose/app.yml",
        )
        .unwrap();
        assert_eq!((patch.added, patch.removed, patch.hunks), (1, 1, 2));
        assert_eq!(
            hunks_of(&patch.patch, "compose/app.yml"),
            vec![
                (1, 3, 1, 2, vec![" a".into(), "-b".into(), " c".into()]),
                (8, 2, 7, 3, vec![" h".into(), "+NEW".into(), " i".into()]),
            ]
        );
    }

    #[test]
    fn zero_side_lengths_follow_patch_convention() {
        let new_file = compose_diff_to_patch(
            &diff(vec![
                line("add", None, Some(1), "x"),
                line("add", None, Some(2), "y"),
            ]),
            "a.yml",
        )
        .unwrap();
        assert_eq!(
            hunks_of(&new_file.patch, "a.yml"),
            vec![(0, 0, 1, 2, vec!["+x".into(), "+y".into()])]
        );

        let deleted = compose_diff_to_patch(
            &diff(vec![
                line("del", Some(1), None, "x"),
                line("del", Some(2), None, "y"),
            ]),
            "a.yml",
        )
        .unwrap();
        assert_eq!(
            hunks_of(&deleted.patch, "a.yml"),
            vec![(1, 2, 0, 0, vec!["-x".into(), "-y".into()])]
        );

        let appended = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), "a"),
                line("add", None, Some(2), "b"),
            ]),
            "a.yml",
        )
        .unwrap();
        assert_eq!(
            hunks_of(&appended.patch, "a.yml"),
            vec![(1, 1, 1, 2, vec![" a".into(), "+b".into()])]
        );
    }

    #[test]
    fn empty_diff_is_not_a_patch() {
        let empty = compose_diff_to_patch(&ComposeDiffData::default(), "a.yml").unwrap();
        assert_eq!(
            empty,
            ComposeDiffPatch {
                patch: String::new(),
                added: 0,
                removed: 0,
                hunks: 0
            }
        );
    }

    #[test]
    fn blank_long_utf8_and_crlf_lines_are_preserved() {
        let long = "x".repeat(300);
        let patch = compose_diff_to_patch(
            &diff(vec![
                line("context", Some(1), Some(1), ""),
                line("del", Some(2), None, "中文删除\r"),
                line("add", None, Some(2), "日本語追加\r"),
                line("context", Some(3), Some(3), &long),
            ]),
            "a.yml",
        )
        .unwrap();
        assert_eq!((patch.added, patch.removed, patch.hunks), (1, 1, 1));
        let body = format!(" \n-中文删除\r\n+日本語追加\r\n {long}\n");
        assert_eq!(
            hunks_of(&patch.patch, "a.yml"),
            vec![(
                1,
                3,
                1,
                3,
                body.split('\n')
                    .filter(|l| !l.is_empty())
                    .map(|l| l.to_owned())
                    .collect()
            )]
        );
        assert!(!patch.patch.contains("\\ No newline at end of file"));
    }

    #[test]
    fn file_header_sanitizes_path_controls() {
        let patch = compose_diff_to_patch(
            &diff(vec![line("add", None, Some(1), "x")]),
            "bad\nname\r\t\"\\.yml",
        )
        .unwrap();
        assert_eq!(patch.patch.lines().count(), 4);
        assert_eq!(patch.patch.lines().next(), Some("--- bad_name____.yml"));
        assert_eq!(patch.patch.lines().nth(1), Some("+++ bad_name____.yml"));
    }

    fn invalid(lines: Vec<ComposeDiffLine>) -> ComposeDiffData {
        ComposeDiffData {
            changed: true,
            added: 1,
            removed: 1,
            lines,
        }
    }

    #[test]
    fn invalid_structured_responses_are_rejected() {
        let cases = vec![
            invalid(vec![line("replace", Some(1), Some(1), "x")]),
            invalid(vec![line("add", None, None, "x")]),
            invalid(vec![line("del", None, None, "x")]),
            invalid(vec![line("context", Some(1), None, "x")]),
            invalid(vec![line("add", Some(1), Some(1), "x")]),
            invalid(vec![line("del", Some(1), Some(1), "x")]),
            invalid(vec![
                line("context", Some(1), Some(1), "a"),
                line("del", Some(5), None, "b"),
            ]),
            invalid(vec![line("context", Some(2), Some(2), "a")]),
            invalid(vec![line("add", None, Some(1), "a\nb")]),
            invalid(vec![line("context", Some(1), Some(1), "a")]),
        ];
        for (idx, case) in cases.iter().enumerate() {
            assert!(
                compose_diff_to_patch(case, "a.yml").is_err(),
                "case {idx} should be invalid"
            );
        }
    }
}
