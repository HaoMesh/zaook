//! 后台任务中心：轮询进度，支持取消任务和清空已结束的记录。

use std::rc::Rc;
use std::time::Duration;

use nsh_base::{alert_dialog, button, progress, theme};
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::icons::{Icon, icon, ui_icon};
use crate::pages::feedback::{busy_label, copy_button, with_text_tooltip};
use crate::ui::{
    ModalFrame, Tone, button_danger_outline, button_secondary_state, card, inline_alert,
    modal_frame, status_badge, tone_fg,
};
use crate::ui_layout::{action_group, empty_state, loading_state, text_tooltip};

/// 轮询间隔：4 秒
const POLL_INTERVAL: Duration = Duration::from_secs(4);

// ---------------------------------------------------------------------------
// 后端 API 契约数据类型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct TaskItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub status: String, // "running" | "done" | "failed" | "cancelled"
    #[serde(default)]
    pub progress: Option<u8>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub cancellable: bool,
    #[serde(default)]
    pub ref_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct TaskList {
    #[serde(default)]
    pub items: Vec<TaskItem>,
    #[serde(default)]
    pub running: usize,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct CancelTaskResp {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ClearTasksResp {
    #[serde(default)]
    pub cleared: usize,
}

// ---------------------------------------------------------------------------
// 格式化与状态辅助函数（公开供单元测试验证）
// ---------------------------------------------------------------------------

/// 格式化耗时：
/// - `< 60,000 ms` 为 `"{secs}s"`
/// - `>= 60,000 ms` 为 `"{mins}m {rem_secs}s"`
pub fn fmt_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 60 {
        format!("{}s", total_secs)
    } else {
        let mins = total_secs / 60;
        let rem_secs = total_secs % 60;
        format!("{}m {}s", mins, rem_secs)
    }
}

/// 状态元数据映射：返回 `(i18n key, Tone)`
pub fn status_meta(status: &str) -> (&'static str, Tone) {
    match status {
        "running" => ("task_ui.status_running", Tone::Success),
        "done" => ("task_ui.status_done", Tone::Success),
        "failed" => ("task_ui.status_failed", Tone::Danger),
        "cancelled" => ("task_ui.status_cancelled", Tone::Muted),
        _ => ("servers_ui.status_unknown", Tone::Muted),
    }
}

/// 根据任务 `kind` 选择对应的图标，覆盖后端 `tasks.start` 实际发出的全部 kind。
pub fn task_kind_icon(kind: &str) -> Icon {
    match kind {
        "backup" | "file_archive" | "file_extract" | "archive" | "compress" | "extract" => {
            Icon::FileArchive
        }
        "file_upload" | "upload" => Icon::Upload,
        "download" => Icon::Download,
        "docker_pull" | "docker" | "app_docker" => Icon::Docker,
        "app_action" | "app_system" | "app_plugin" => Icon::Modules,
        "disk_scan" => Icon::HardDrive,
        "copy" => Icon::Copy,
        "delete" | "remove" => Icon::Trash2,
        _ => Icon::Refresh,
    }
}

/// 计算有效耗时（优先取 `elapsed_ms`，若为 0 且有 `finished_at_ms` 则用时间差兜底）
pub fn effective_elapsed_ms(item: &TaskItem) -> u64 {
    if item.elapsed_ms > 0 {
        item.elapsed_ms
    } else if let Some(fin) = item.finished_at_ms {
        fin.saturating_sub(item.started_at_ms)
    } else {
        0
    }
}

/// 判断是否有已结束（可清空）的任务
pub fn has_finished_tasks(items: &[TaskItem]) -> bool {
    items.iter().any(|i| i.status != "running")
}

// ---------------------------------------------------------------------------
// 状态管理器
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
enum TaskAction {
    Cancel { id: String, target: String },
    ClearFinished,
}

#[derive(Clone, Copy)]
pub struct TaskCenterState {
    pub open: Signal<bool>,
    pub items: Signal<Vec<TaskItem>>,
    pub running_count: Signal<usize>,
    pub total_count: Signal<usize>,
    pub error_msg: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    confirming: Signal<bool>,
    pub action_busy: Signal<bool>,
    pub alive: Signal<bool>,
    pub loaded: Signal<bool>,
    loading: Signal<bool>,
    pub poll_gen: Signal<u64>,
    pub owner: Owner,
}

impl TaskCenterState {
    pub fn new() -> Self {
        let owner = Owner::current();
        let state = Self {
            open: signal(false),
            items: signal(Vec::new()),
            running_count: signal(0),
            total_count: signal(0),
            error_msg: signal(None),
            notice: signal(None),
            confirming: signal(false),
            action_busy: signal(false),
            alive: signal(true),
            loaded: signal(false),
            loading: signal(false),
            poll_gen: signal(0),
            owner,
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    pub fn stop(self) {
        self.alive.set(false);
        self.poll_gen
            .set(self.poll_gen.get_untracked().wrapping_add(1));
    }

    pub fn fetch_tasks(self, silent: bool) {
        if !self.alive.get_untracked()
            || self.loading.get_untracked()
            || self.action_busy.get_untracked()
        {
            return;
        }
        self.loading.set(true);
        if !silent {
            self.error_msg.set(None);
        }
        let generation = self.poll_gen.get_untracked();
        crate::spawn_root(self.owner, async move {
            let result = crate::api_get_authed::<TaskList>("/api/v1/tasks").await;
            if self.poll_gen.get_untracked() != generation {
                return;
            }
            self.loading.set(false);
            match result {
                Ok(list) => {
                    self.items.set(list.items);
                    self.running_count.set(list.running);
                    self.total_count.set(list.total);
                    self.loaded.set(true);
                }
                Err(err)
                    if !silent || (self.open.get_untracked() && !self.loaded.get_untracked()) =>
                {
                    self.error_msg
                        .set(Some(nsh_core::t!("task_ui.load_failed", err = err)));
                }
                Err(_) => {}
            }
        });
    }

    /// 危险操作由系统弹窗二次确认；确认后才发请求。
    fn request_action(self, action: TaskAction) {
        if self.action_busy.get_untracked() || self.confirming.get_untracked() {
            return;
        }
        let (title, warning, confirm_label) = match &action {
            TaskAction::Cancel { target, .. } => (
                nsh_core::t!("core5_task_cancel"),
                nsh_core::t!("core5_task_cancel_scope", task = target.as_str()),
                nsh_core::t!("core5_task_cancel"),
            ),
            TaskAction::ClearFinished => (
                nsh_core::t!("task_ui.clear_finished"),
                nsh_core::t!("core5_tasks_clear_scope"),
                nsh_core::t!("task_ui.clear_finished"),
            ),
        };
        self.error_msg.set(None);
        self.notice.set(None);
        let shown = alert_dialog()
            .title(title)
            .description(warning)
            .cancel("cancel", nsh_core::t!("common.cancel"))
            .destructive("confirm", confirm_label)
            .close_on_escape(true)
            .show();
        if shown.closer().is_none() {
            return;
        }
        self.confirming.set(true);
        crate::spawn_root(self.owner, async move {
            let reply = shown.await;
            self.confirming.set(false);
            if reply.is_ok_and(|result| result.action.as_deref() == Some("confirm")) {
                self.submit_action(action);
            }
        });
    }

    fn submit_action(self, action: TaskAction) {
        if self.action_busy.get_untracked() {
            return;
        }
        self.action_busy.set(true);
        self.error_msg.set(None);
        self.poll_gen
            .update(|generation| *generation = generation.wrapping_add(1));
        self.loading.set(false);
        crate::spawn_root(self.owner, async move {
            let result = match &action {
                TaskAction::Cancel { id, target } => {
                    let path = format!("/api/v1/tasks/{}/cancel", urlencoding_path(id));
                    crate::api_post_authed::<CancelTaskResp>(&path, &json!({}))
                        .await
                        .map(|_| nsh_core::t!("core5_task_cancelled", task = target.as_str()))
                        .map_err(|err| nsh_core::t!("task_ui.cancel_failed", err = err))
                }
                TaskAction::ClearFinished => {
                    crate::api_post_authed::<ClearTasksResp>("/api/v1/tasks/clear", &json!({}))
                        .await
                        .map(|response| {
                            nsh_core::t!("core5_tasks_cleared", count = response.cleared)
                        })
                        .map_err(|err| nsh_core::t!("task_ui.clear_failed", err = err))
                }
            };
            if !self.alive.get_untracked() {
                return;
            }
            self.action_busy.set(false);
            match result {
                Ok(notice) => {
                    if matches!(action, TaskAction::ClearFinished) {
                        self.items
                            .update(|items| items.retain(|item| item.status == "running"));
                        let running = self.items.with_untracked(Vec::len);
                        self.running_count.set(running);
                        self.total_count.set(running);
                    }
                    self.notice.set(Some(notice));
                    self.fetch_tasks(false);
                }
                Err(error) => self.error_msg.set(Some(error)),
            }
        });
    }
}

/// 简易路径安全编码（替换斜杠等防注入，一般 id 不含特殊字符）
fn urlencoding_path(s: &str) -> String {
    s.replace('/', "%2F")
}

// ---------------------------------------------------------------------------
// 顶栏入口按钮与弹出面板组件
// ---------------------------------------------------------------------------

/// 后台任务中心入口及弹出面板；`compact` 为真时只显示图标与计数徽标。
pub fn task_center(compact: impl Fn() -> bool + 'static) -> impl IntoElement {
    let compact: Rc<dyn Fn() -> bool> = Rc::new(compact);
    let state = TaskCenterState::new();

    // 挂载时初始抓取一次
    state.fetch_tasks(true);

    // 启动 4 秒循环轮询
    {
        let st = state;
        set_interval(POLL_INTERVAL, move || {
            if !st.alive.get_untracked() {
                return;
            }
            st.fetch_tasks(true);
        });
    }

    // 组件清理时销毁生命周期
    cleanup({
        let st = state;
        move || st.stop()
    });

    let st_btn = state;
    let st_panel = state;
    let compact_btn = compact.clone();
    let compact_text = compact;

    view()
        .flex_row()
        .items_center()
        .child(
            // 入口按钮
            button()
                .h(px(30.0))
                .px(move || px(if compact_btn() { 7.0 } else { 10.0 }))
                .flex_row()
                .items_center()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .hover(move |s| s.bg(move || theme().accent))
                .accessibility_label(t!("core6_task_title"))
                .tooltip(text_tooltip(t!("core6_task_title")))
                .on_press(move || {
                    st_btn.open.set(true);
                    st_btn.fetch_tasks(false);
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Refresh).text_color(move || theme().foreground))
                        .child(when(
                            move || !compact_text(),
                            move || {
                                text(t!("core6_task_title"))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().foreground)
                            },
                        ))
                        .child(when(
                            move || st_btn.running_count.get() > 0,
                            move || {
                                let running = st_btn.running_count;
                                view()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(999.0))
                                    .bg(move || tone_fg(Tone::Success).opacity(0.14))
                                    .child(
                                        text(move || running.get().to_string())
                                            .text_color(move || tone_fg(Tone::Success))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                            },
                        )),
                ),
        )
        .child(when(
            move || st_panel.open.get(),
            move || {
                dynamic(move || {
                    let close = Rc::new(move || st_panel.open.set(false));
                    let footer = action_group().child(button_danger_outline(
                        nsh_core::t!("task_ui.clear_finished"),
                        move || {
                            st_panel.action_busy.get()
                                || !st_panel.items.with(|items| has_finished_tasks(items))
                        },
                        move || st_panel.request_action(TaskAction::ClearFinished),
                    ));
                    modal_frame(
                        ModalFrame::new(
                            t!("core6_task_title"),
                            460.0,
                            close,
                            render_task_panel_content(st_panel),
                        )
                        .subtitle(nsh_core::t!("core3_task_subtitle"))
                        .footer(footer),
                    )
                    .into_element()
                })
            },
        ))
}

/// 渲染后台任务弹出面板内部主体
fn render_task_panel_content(st: TaskCenterState) -> View {
    let st_alert = st;
    let st_empty = st;
    let st_list = st;
    let st_summary = st;

    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(10.0))
        .child(
            action_group()
                .gap(px(8.0))
                .child(status_badge(
                    move || {
                        let run = st_summary.running_count.get();
                        nsh_core::t!("task_ui.running_count", count = run)
                    },
                    move || {
                        if st_summary.running_count.get() > 0 {
                            Tone::Success
                        } else {
                            Tone::Muted
                        }
                    },
                ))
                .child(status_badge(
                    move || {
                        let total = st_summary.total_count.get();
                        nsh_core::t!("core3_task_total_count", count = total)
                    },
                    || Tone::Info,
                )),
        )
        .child(dynamic(move || {
            st.notice
                .get()
                .map(|msg| inline_alert(msg, || Tone::Success))
        }))
        .child(when(
            move || st_alert.error_msg.get().is_some(),
            move || {
                let err_sig = st_alert.error_msg;
                inline_alert(move || err_sig.get().unwrap_or_default(), || Tone::Danger)
            },
        ))
        .child(when(
            move || st_empty.items.with(Vec::is_empty) && st_empty.loading.get(),
            move || loading_state(nsh_core::t!("core3_task_loading")),
        ))
        .child(when(
            move || {
                st_empty.items.with(Vec::is_empty)
                    && !st_empty.loading.get()
                    && st_empty.loaded.get()
                    && st_empty.error_msg.with(Option::is_none)
            },
            move || {
                let refresh_state = st_empty;
                empty_state(
                    nsh_core::t!("core3_task_empty_title"),
                    Some(nsh_core::t!("core3_task_empty_desc")),
                    Some(
                        button_secondary_state(
                            nsh_core::t!("common.refresh"),
                            move || refresh_state.loading.get() || refresh_state.action_busy.get(),
                            move || refresh_state.fetch_tasks(false),
                        )
                        .into_element(),
                    ),
                )
            },
        ))
        .child(when(
            move || st.error_msg.with(Option::is_some),
            move || {
                button_secondary_state(
                    busy_label(
                        nsh_core::t!("common.retry"),
                        nsh_core::t!("core5_refreshing"),
                        move || st.loading.get(),
                    ),
                    move || st.loading.get(),
                    move || st.fetch_tasks(false),
                )
            },
        ))
        .child(when(
            move || !st_list.items.with(Vec::is_empty),
            move || {
                list(
                    move || st_list.items.with(Vec::len),
                    move |at| render_task_item(st_list, at.index()),
                )
                .key_at(move |index| {
                    st_list.items.with(|items| {
                        items
                            .get(index)
                            .map_or_else(String::new, |task| task.id.clone())
                    })
                })
                .estimated_item_size(px(140.0))
                .label(nsh_core::t!("core6_task_title"))
                .w_full()
                .min_w(px(0.0))
                .h(px(360.0))
            },
        ))
}

fn task_kind_meta(kind: &str) -> (&'static str, Tone) {
    let key = match kind {
        "backup" => "core6_kind_backup",
        "file_archive" | "archive" | "compress" => "core6_task_kind_archive",
        "file_extract" | "extract" => "core6_task_kind_extract",
        "file_upload" | "upload" => "files_ui.upload",
        "download" => "files_ui.download",
        "docker_pull" | "docker" | "app_docker" => "nav.docker",
        "app_action" | "app_system" | "app_plugin" => "core6_task_kind_app_action",
        "disk_scan" => "core6_task_kind_disk_scan",
        "copy" => "files_ui.copy",
        "delete" | "remove" => "common.delete",
        _ => return ("servers_ui.status_unknown", Tone::Muted),
    };
    (key, Tone::Info)
}

/// 渲染第 `index` 条任务卡片：按位置从列表信号读取，虚拟列表复用时仍响应式更新。
fn render_task_item(st: TaskCenterState, index: usize) -> View {
    let items = st.items;
    let id = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.id.clone())
        })
    };
    let title = move || {
        items.with(|list| {
            list.get(index).map_or_else(String::new, |task| {
                if task.title.is_empty() {
                    task.id.clone()
                } else {
                    task.title.clone()
                }
            })
        })
    };
    let elapsed = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| fmt_elapsed(effective_elapsed_ms(task)))
        })
    };
    let status_label = move || {
        items.with(|list| {
            t!(list.get(index).map_or("servers_ui.status_unknown", |task| {
                status_meta(&task.status).0
            }))
        })
    };
    let status_tone = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Tone::Muted, |task| status_meta(&task.status).1)
        })
    };
    let kind_label = move || {
        items.with(|list| {
            t!(list.get(index).map_or("servers_ui.status_unknown", |task| {
                task_kind_meta(&task.kind).0
            }))
        })
    };
    let kind_tone = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Tone::Muted, |task| task_kind_meta(&task.kind).1)
        })
    };
    let kind_icon = move || {
        items.with(|list| {
            list.get(index)
                .map_or(Icon::Refresh, |task| task_kind_icon(&task.kind))
        })
    };
    let target = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.target.clone())
        })
    };
    let detail = move || {
        items.with(|list| {
            list.get(index)
                .map_or_else(String::new, |task| task.detail.clone())
        })
    };
    let progress_pct = move || {
        items.with(|list| {
            list.get(index)
                .and_then(|task| task.progress)
                .map(|pct| pct.min(100))
        })
    };
    let cancellable = move || {
        items.with(|list| {
            list.get(index)
                .is_some_and(|task| task.cancellable && task.status == "running")
        })
    };

    card().mb(px(8.0)).p(px(12.0)).child(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(
                // 第一行：图标 + 标题 + 状态徽标
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(dynamic(move || {
                                ui_icon(kind_icon(), 16.0)
                                    .text_color(move || theme().muted_foreground)
                            }))
                            .child(
                                with_text_tooltip(
                                    text(title)
                                        .min_w(px(0.0))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().foreground),
                                    title,
                                )
                                .flex_1(),
                            ),
                    )
                    .child(
                        view()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                text(elapsed)
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(status_badge(status_label, status_tone)),
                    ),
            )
            .child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(status_badge(kind_label, kind_tone))
                    .child(when(
                        move || !target().is_empty(),
                        move || {
                            with_text_tooltip(crate::ui_layout::td_muted(target), target).flex_1()
                        },
                    ))
                    .child(copy_button(nsh_core::t!("core5_task_id"), move || {
                        id().into()
                    })),
            )
            .child(when(
                move || progress_pct().is_some(),
                move || {
                    view()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            view().flex_row().items_center().justify_between().child(
                                text(move || {
                                    let pct = progress_pct().unwrap_or(0);
                                    nsh_core::t!("task_ui.progress", pct = pct)
                                })
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                            ),
                        )
                        .child(
                            progress()
                                .w_full()
                                .h(px(6.0))
                                .value(move || progress_pct().unwrap_or(0) as f32)
                                .accessibility_label(nsh_core::t!("task_ui.progress_label"))
                                .track_class("w-full h-full rounded-full bg-muted overflow-hidden")
                                .indicator_class("h-full rounded-full bg-primary"),
                        )
                },
            ))
            .child(when(
                move || !detail().is_empty(),
                move || with_text_tooltip(crate::ui_layout::td_muted(detail), detail),
            ))
            .child(when(cancellable, move || {
                view()
                    .flex_row()
                    .justify_end()
                    .mt(px(4.0))
                    .child(button_danger_outline(
                        move || {
                            if st.action_busy.get() {
                                nsh_core::t!("core4_task_cancelling").to_string()
                            } else {
                                nsh_core::t!("core5_task_cancel").to_string()
                            }
                        },
                        move || st.action_busy.get(),
                        move || {
                            st.request_action(TaskAction::Cancel {
                                id: id(),
                                target: title(),
                            })
                        },
                    ))
            })),
    )
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fmt_elapsed() {
        assert_eq!(fmt_elapsed(0), "0s");
        assert_eq!(fmt_elapsed(999), "0s");
        assert_eq!(fmt_elapsed(45_200), "45s");
        assert_eq!(fmt_elapsed(60_000), "1m 0s");
        assert_eq!(fmt_elapsed(125_000), "2m 5s");
        assert_eq!(fmt_elapsed(3_661_000), "61m 1s");
    }

    #[test]
    fn test_status_meta() {
        let (lbl_r, tone_r) = status_meta("running");
        assert_eq!(lbl_r, "task_ui.status_running");
        assert_eq!(tone_r, Tone::Success);

        let (lbl_d, tone_d) = status_meta("done");
        assert_eq!(lbl_d, "task_ui.status_done");
        assert!(tone_d == Tone::Success);

        let (lbl_f, tone_f) = status_meta("failed");
        assert_eq!(lbl_f, "task_ui.status_failed");
        assert!(tone_f == Tone::Danger);

        let (lbl_c, tone_c) = status_meta("cancelled");
        assert_eq!(lbl_c, "task_ui.status_cancelled");
        assert!(tone_c == Tone::Muted);

        let (lbl_u, tone_u) = status_meta("unknown_val");
        assert_eq!(lbl_u, "servers_ui.status_unknown");
        assert!(tone_u == Tone::Muted);
    }

    #[test]
    fn test_task_kind_icons_cover_backend_kinds() {
        for kind in [
            "backup",
            "file_upload",
            "file_archive",
            "file_extract",
            "disk_scan",
            "docker_pull",
            "app_action",
            "app_system",
            "app_docker",
            "app_plugin",
        ] {
            assert_ne!(
                task_kind_icon(kind),
                Icon::Refresh,
                "kind {kind} has no icon"
            );
        }
        assert_eq!(task_kind_icon("backup"), Icon::FileArchive);
        assert_eq!(task_kind_icon("docker_pull"), Icon::Docker);
        assert_eq!(task_kind_icon("disk_scan"), Icon::HardDrive);
    }

    #[test]
    fn test_has_finished_tasks() {
        let items_all_running = vec![TaskItem {
            id: "1".into(),
            status: "running".into(),
            ..Default::default()
        }];
        assert!(!has_finished_tasks(&items_all_running));

        let items_mixed = vec![
            TaskItem {
                id: "1".into(),
                status: "running".into(),
                ..Default::default()
            },
            TaskItem {
                id: "2".into(),
                status: "done".into(),
                ..Default::default()
            },
        ];
        assert!(has_finished_tasks(&items_mixed));
    }

    #[test]
    fn test_effective_elapsed_ms() {
        let item1 = TaskItem {
            elapsed_ms: 12000,
            started_at_ms: 1000,
            finished_at_ms: Some(15000),
            ..Default::default()
        };
        assert_eq!(effective_elapsed_ms(&item1), 12000);

        let item2 = TaskItem {
            elapsed_ms: 0,
            started_at_ms: 1000,
            finished_at_ms: Some(6000),
            ..Default::default()
        };
        assert_eq!(effective_elapsed_ms(&item2), 5000);
    }

    #[test]
    fn test_task_center_state_init() {
        crate::with_page_owner(|| {
            let state = TaskCenterState::new();
            assert!(!state.open.get());
            assert_eq!(state.running_count.get(), 0);
            assert_eq!(state.total_count.get(), 0);
            assert!(state.items.get().is_empty());
            state.stop();
            assert!(!state.alive.get());
        });
    }
}
