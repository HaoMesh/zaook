//! Docker 管理：宝塔式分页（总览 / 容器 / 本地镜像 / Compose / 网络 / 卷 / 设置等）
//! + 日志流 + 进容器终端 + Compose 差异编辑与备份回滚。

mod compose;
mod containers;
mod logs;
mod overview;
mod resources;

use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::text_view::PartStyle;
use nsh_base::{DataTableColumn, DataTableStyles, alert_dialog, theme, toggle, toggle_group};
#[allow(unused_imports)]
use nsh_base::{tab, tabs};
use nsh_core::element::StyleRefinement;
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::encode_segment;
use crate::files_ui::copy_button;
// 子模块（compose / logs）经 `use super::*` 复用这些弹窗原语。
#[allow(unused_imports)]
use crate::ui::{ModalFrame, filter_chip, modal, modal_frame, mono_font};
use crate::ui::{
    Tone, button_danger_outline, button_primary, button_secondary_state, card, inline_alert,
    status_badge,
};
// text_tooltip 由子模块经 `use super::*` 使用。
#[allow(unused_imports)]
use crate::ui_layout::{ModuleTab, module_tabs, page_shell, text_tooltip};

const POLL_INTERVAL: Duration = Duration::from_secs(8);

// ---------------------------------------------------------------------------
// 后端 API 数据结构（严格对齐阶段 7 契约）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct ContainersSummary {
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub running: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub paused: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub stopped: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct CountSummary {
    #[serde(default)]
    pub total: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct DiskUsageItem {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub active: u64,
    #[serde(default)]
    pub size: String,
    #[serde(default)]
    pub reclaimable: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct DockerSummary {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub server_version: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub api_version: Option<String>,
    #[serde(default)]
    pub compose_version: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub os: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub arch: Option<String>,
    #[serde(default)]
    pub containers: ContainersSummary,
    #[serde(default)]
    pub images: CountSummary,
    #[serde(default)]
    pub volumes: CountSummary,
    #[serde(default)]
    pub networks: CountSummary,
    #[serde(default)]
    pub disk_usage: Vec<DiskUsageItem>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct ContainerView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub short_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub image_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub command: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub created_at: String,
    #[serde(default)]
    pub ports: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub service: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub config_files: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct ImageView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub short_id: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub dangling: bool,
    #[serde(default)]
    pub size: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct NetworkView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub short_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub ipv6: bool,
    #[serde(default)]
    pub containers: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct VolumeView {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub mountpoint: String,
    #[serde(default)]
    pub dangling: bool,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[allow(dead_code)]
pub(super) struct ComposeContainerRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub service: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct ComposeProject {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub working_dir: String,
    #[serde(default)]
    pub config_files: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub containers: Vec<ComposeContainerRef>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ItemsData<T> {
    #[serde(default)]
    items: Vec<T>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ActionMessageData {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub reclaimed: String,
}

// ---------------------------------------------------------------------------
// API 与辅助原语
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(super) struct DockerApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// 读取资源列表：各分页签与总览共用同一批 Docker API。
pub(super) async fn fetch_items<T: DeserializeOwned + Default>(
    endpoint: &str,
) -> Result<Vec<T>, DockerApiError> {
    api_req::<ItemsData<T>>("GET", endpoint, None)
        .await
        .map(|d| d.items)
}

pub(super) async fn api_req<T: DeserializeOwned>(
    method: &str,
    endpoint: &str,
    body: Option<&Value>,
) -> Result<T, DockerApiError> {
    let path = format!("/api/v1/docker/{}", endpoint.trim_start_matches('/'));
    let (status, raw) = crate::api_send(
        method,
        &path,
        body,
        crate::session_token().as_deref(),
        crate::session_csrf().as_deref(),
    )
    .await
    .map_err(|message| DockerApiError {
        status: 0,
        code: String::new(),
        message,
    })?;

    if (200..300).contains(&status) {
        crate::decode_api::<T>(status, &raw).map_err(|message| DockerApiError {
            status,
            code: String::new(),
            message,
        })
    } else if let Ok(env) = serde_json::from_str::<crate::ApiErrorEnvelope>(&raw) {
        let code = env.error.code;
        let msg = env.error.message.trim().to_owned();
        let message = if !msg.is_empty() {
            msg
        } else {
            match code.as_str() {
                "docker_unavailable" => t!("docker_ui.err_unavailable"),
                "module_disabled" => t!("docker_ui.err_module_disabled"),
                "container_not_running" => t!("docker_ui.err_container_not_running"),
                _ => crate::decode_api_error(status, &raw),
            }
        };
        Err(DockerApiError {
            status,
            code,
            message,
        })
    } else {
        Err(DockerApiError {
            status,
            code: String::new(),
            message: crate::decode_api_error(status, &raw),
        })
    }
}

/// 资源清理：`POST /api/v1/docker/prune`，scope 由后端白名单校验。
async fn prune_scope(
    scope: &str,
    all: bool,
    until: &'static str,
) -> Result<ActionMessageData, DockerApiError> {
    api_req::<ActionMessageData>(
        "POST",
        "prune",
        Some(&json!({
            "scope": scope,
            "confirm": true,
            "all": all,
            "until": if until.is_empty() { Value::Null } else { json!(until) },
        })),
    )
    .await
}

pub(super) fn dark_bg() -> AdaptiveColor {
    let c = theme().background.dark;
    AdaptiveColor { light: c, dark: c }
}

pub(super) fn dark_fg() -> AdaptiveColor {
    let c = theme().foreground.dark;
    AdaptiveColor { light: c, dark: c }
}

pub(super) fn dark_muted() -> AdaptiveColor {
    let c = theme().muted_foreground.dark;
    AdaptiveColor { light: c, dark: c }
}

pub(super) fn dark_err() -> AdaptiveColor {
    let c = theme().destructive.dark;
    AdaptiveColor { light: c, dark: c }
}

pub(super) fn small_btn(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button_secondary_state(label, disabled, on_press)
        .h(px(28.0))
        .px(px(10.0))
}

pub(super) fn small_danger_btn(
    label: impl IntoReactive<SharedString> + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button_danger_outline(label, disabled, on_press)
        .h(px(28.0))
        .px(px(10.0))
}

/// 原生筛选组：`toggle_group()` + `toggle()`，选中项由调用方的 Signal 决定。
pub(super) fn filter_group<T: Copy + PartialEq + 'static>(
    current: Signal<T>,
    accessibility_label: impl Into<SharedString>,
    items: Vec<(T, String)>,
) -> impl IntoElement {
    toggle_group()
        .axis(nsh_core::geometry::Axis::Horizontal)
        .accessibility_label(accessibility_label.into())
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.0))
        .children(items.into_iter().map(move |(value, label)| {
            let shown = label.clone();
            let active = move || current.get() == value;
            toggle()
                .pressed(active)
                .accessibility_label(label)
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
                .on_change(move |_: &bool| current.set(value))
                .child(
                    text(shown)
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
}

/// 原生数据表列：键名、表头与宽度（宽度可被用户拖拽改变）。
pub(super) fn dt_column(key: &str, title: impl Into<SharedString>, width: f32) -> DataTableColumn {
    let mut column = DataTableColumn::default();
    column.key = key.to_string().into();
    column.title = Some(title.into());
    column.width = Some(px(width));
    column.min_width = Some(px(48.0));
    column
}

/// 原生数据表的部件样式：卡片底、表头与单元格分隔线，颜色全部取自 theme()。
pub(super) fn dt_styles() -> DataTableStyles {
    let mut styles = DataTableStyles::default();
    styles.root = Some(PartStyle(
        StyleRefinement::default()
            .bg(move || theme().card)
            .border_1()
            .border_color(move || theme().border)
            .rounded(px(8.0))
            .into(),
    ));
    styles.header = Some(PartStyle(
        StyleRefinement::default()
            .bg(move || theme().background)
            .border_b_1()
            .border_color(move || theme().border)
            .into(),
    ));
    styles.header_cell = Some(PartStyle(
        StyleRefinement::default()
            .px(px(8.0))
            .py(px(6.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground)
            .into(),
    ));
    styles.cell = Some(PartStyle(
        StyleRefinement::default()
            .px(px(8.0))
            .border_b_1()
            .border_color(move || theme().border)
            .text_size(px(12.0))
            .text_color(move || theme().foreground)
            .into(),
    ));
    styles.row_hover = Some(PartStyle(
        StyleRefinement::default().bg(move || theme().accent).into(),
    ));
    styles.row_selected = Some(PartStyle(
        StyleRefinement::default().bg(move || theme().accent).into(),
    ));
    styles
}

// ---------------------------------------------------------------------------
// 状态与确认弹窗定义
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // 预留 Tab 与其视图，当前导航入口未全部启用
pub(super) enum DockerTab {
    Overview,
    AppStore,
    Websites,
    Containers,
    RemoteImages,
    LocalImages,
    Compose,
    Networks,
    Volumes,
    Registry,
    Settings,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Disruption {
    Stop,
    Restart,
    Pause,
}

impl Disruption {
    fn api_value(&self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Pause => "pause",
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Stop => t!("docker_ui.btn_stop"),
            Self::Restart => t!("docker_ui.btn_restart"),
            Self::Pause => t!("docker_ui.btn_pause"),
        }
    }

    fn impact(&self, name: &str) -> String {
        match self {
            Self::Stop => t!("system5_docker_stop_impact", name = name),
            Self::Restart => t!("system5_docker_restart_impact", name = name),
            Self::Pause => t!("system5_docker_pause_impact", name = name),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ConfirmModal {
    ContainerRemove {
        id: String,
        name: String,
    },
    ContainerDisruption {
        id: String,
        name: String,
        action: Disruption,
    },
    ComposeDisruption {
        project: String,
        action: Disruption,
    },
    ImageRemove {
        id: String,
        label: String,
    },
    PruneImages,
    PruneContainers,
    NetworkRemove {
        id: String,
        name: String,
    },
    VolumeRemove {
        name: String,
    },
    PruneNetworks,
    PruneVolumes,
    PruneBuildCache,
    ComposeDown {
        project: String,
    },
    ComposeRollback {
        path: String,
        backup: String,
    },
}

impl ConfirmModal {
    fn title(&self) -> String {
        match self {
            Self::ContainerRemove { .. } => t!("docker_ui.confirm_container_remove_title"),
            Self::ContainerDisruption { action, .. } | Self::ComposeDisruption { action, .. } => {
                action.label()
            }
            Self::ImageRemove { .. } => t!("docker_ui.confirm_image_remove_title"),
            Self::PruneImages => t!("docker_ui.confirm_prune_images_title"),
            Self::PruneContainers => t!("docker_ui.confirm_prune_containers_title"),
            Self::NetworkRemove { .. } => t!("docker_ui.confirm_network_remove_title"),
            Self::VolumeRemove { .. } => t!("docker_ui.confirm_volume_remove_title"),
            Self::PruneNetworks => t!("docker_ui.confirm_prune_networks_title"),
            Self::PruneVolumes => t!("docker_ui.confirm_prune_volumes_title"),
            Self::PruneBuildCache => t!("docker_ui.confirm_prune_build_cache_title"),
            Self::ComposeDown { .. } => t!("docker_ui.confirm_compose_down_title"),
            Self::ComposeRollback { .. } => t!("docker_ui.confirm_compose_rollback_title"),
        }
    }

    fn body(&self) -> String {
        match self {
            Self::ContainerRemove { name, .. } => {
                t!(
                    "docker_ui.confirm_container_remove_body",
                    name = name.clone()
                )
            }
            Self::ContainerDisruption { name, action, .. } => action.impact(name),
            Self::ComposeDisruption { project, action } => action.impact(project),
            Self::ImageRemove { label, .. } => {
                t!("docker_ui.confirm_image_remove_body", name = label.clone())
            }
            Self::PruneImages => t!("docker_ui.confirm_prune_images_body"),
            Self::PruneContainers => t!("docker_ui.confirm_prune_containers_body"),
            Self::NetworkRemove { name, .. } => {
                t!("system5_docker_remove_network_impact", name = name)
            }
            Self::VolumeRemove { name } => {
                t!("docker_ui.confirm_volume_remove_body", name = name.clone())
            }
            Self::PruneNetworks => t!("docker_ui.confirm_prune_networks_body"),
            Self::PruneVolumes => t!("docker_ui.confirm_prune_volumes_body"),
            Self::PruneBuildCache => t!("docker_ui.confirm_prune_build_cache_body"),
            Self::ComposeDown { project } => {
                t!(
                    "docker_ui.confirm_compose_down_body",
                    name = project.clone()
                )
            }
            Self::ComposeRollback { backup, .. } => {
                t!(
                    "docker_ui.confirm_compose_rollback_body",
                    backup = backup.clone()
                )
            }
        }
    }

    fn is_prune(&self) -> bool {
        matches!(
            self,
            Self::PruneImages
                | Self::PruneContainers
                | Self::PruneNetworks
                | Self::PruneVolumes
                | Self::PruneBuildCache
        )
    }

    fn confirm_label(&self) -> String {
        match self {
            Self::ContainerRemove { .. }
            | Self::ImageRemove { .. }
            | Self::NetworkRemove { .. }
            | Self::VolumeRemove { .. } => t!("docker_ui.delete"),
            Self::ContainerDisruption { action, .. } | Self::ComposeDisruption { action, .. } => {
                action.label()
            }
            Self::PruneImages
            | Self::PruneContainers
            | Self::PruneNetworks
            | Self::PruneVolumes
            | Self::PruneBuildCache => t!("docker_ui.btn_prune"),
            _ => t!("docker_ui.confirm"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ComposeCreateResp {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub dir: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub path: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct PullResp {
    #[serde(default)]
    pub message: String,
}

pub(crate) struct DockerInner {
    owner: Owner,
    alive: Rc<Cell<bool>>,
    paused: Rc<Cell<bool>>,
    started: Rc<Cell<bool>>,
    poll_gen: Cell<u64>,
    tab: Signal<DockerTab>,
    summary: Signal<Option<DockerSummary>>,
    summary_loading: Signal<bool>,
    tab_loading: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<SharedString>>,
    notice: Signal<Option<SharedString>>,
    overview_loaded: Signal<bool>,
    containers: Signal<Vec<ContainerView>>,
    containers_loaded: Signal<bool>,
    container_filter: Signal<containers::ContainerFilter>,
    images: Signal<Vec<ImageView>>,
    images_loaded: Signal<bool>,
    image_filter: Signal<resources::ImageFilter>,
    networks: Signal<Vec<NetworkView>>,
    networks_loaded: Signal<bool>,
    network_filter: Signal<resources::NetworkFilter>,
    volumes: Signal<Vec<VolumeView>>,
    volumes_loaded: Signal<bool>,
    volume_filter: Signal<resources::VolumeFilter>,
    compose_projects: Signal<Vec<ComposeProject>>,
    compose_loaded: Signal<bool>,
    confirm: Signal<Option<ConfirmModal>>,
    confirm_error: Signal<Option<SharedString>>,
    prune_all: Signal<bool>,
    prune_until: Signal<&'static str>,
    /// 原生确认弹窗的关闭句柄：卸载或重置时把它从屏幕上撤下。
    confirm_closer: RefCell<Option<DialogCloser>>,
    logs: logs::LogModalState,
    editor: compose::ComposeEditorState,
    pub(super) create_open: Signal<bool>,
    pub(super) create_name: Signal<String>,
    pub(super) create_dir: Signal<String>,
    pub(super) create_content: Signal<String>,
    pub(super) create_error: Signal<Option<SharedString>>,
    pub(super) create_busy: Signal<bool>,
    pub(super) pull_open: Signal<bool>,
    pub(super) pull_image: Signal<String>,
    pub(super) pull_error: Signal<Option<SharedString>>,
    pub(super) pull_busy: Signal<bool>,
}

#[derive(Clone)]
pub(crate) struct DockerState {
    inner: Rc<DockerInner>,
}

impl Deref for DockerState {
    type Target = DockerInner;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DockerState {
    pub(crate) fn new() -> Self {
        let owner = Owner::current();
        let state = Self {
            inner: Rc::new(DockerInner {
                owner,
                alive: Rc::new(Cell::new(false)),
                paused: Rc::new(Cell::new(false)),
                started: Rc::new(Cell::new(false)),
                poll_gen: Cell::new(0),
                tab: signal(DockerTab::Overview),
                summary: signal(None),
                summary_loading: signal(false),
                tab_loading: signal(false),
                busy: signal(false),
                error: signal(None),
                notice: signal(None),
                overview_loaded: signal(false),
                containers: signal(Vec::new()),
                containers_loaded: signal(false),
                container_filter: signal(containers::ContainerFilter::All),
                images: signal(Vec::new()),
                images_loaded: signal(false),
                image_filter: signal(resources::ImageFilter::All),
                networks: signal(Vec::new()),
                networks_loaded: signal(false),
                network_filter: signal(resources::NetworkFilter::All),
                volumes: signal(Vec::new()),
                volumes_loaded: signal(false),
                volume_filter: signal(resources::VolumeFilter::All),
                compose_projects: signal(Vec::new()),
                compose_loaded: signal(false),
                confirm: signal(None),
                confirm_error: signal(None),
                prune_all: signal(false),
                prune_until: signal(""),
                confirm_closer: RefCell::new(None),
                logs: logs::LogModalState::new(owner),
                editor: compose::ComposeEditorState::new(owner),
                create_open: signal(false),
                create_name: signal(String::new()),
                create_dir: signal("/opt/".to_string()),
                create_content: signal(String::new()),
                create_error: signal(None),
                create_busy: signal(false),
                pull_open: signal(false),
                pull_image: signal(String::new()),
                pull_error: signal(None),
                pull_busy: signal(false),
            }),
        };
        crate::command_ui::bridge_plain(state.notice, Tone::Success);
        state
    }

    pub(crate) fn ensure_started(&self) {
        if !self.started.replace(true) {
            self.alive.set(true);
            self.load_summary(false, true);
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        let was_paused = self.paused.replace(paused);
        // 首次探测失败或 Docker 不可用时没有轮询，重新打开页面需再次探测。
        if was_paused
            && !paused
            && self.started.get()
            && !self.summary_loading.get_untracked()
            && self
                .summary
                .with_untracked(|s| s.as_ref().is_none_or(|v| !v.available))
        {
            self.load_summary(false, true);
        }
    }

    // App 随后释放本次登录的 Owner，连同列表、日志缓存、编辑器草稿和在途任务。
    pub(crate) fn reset(&self) {
        self.alive.set(false);
        self.started.set(false);
        self.paused.set(false);
        self.poll_gen.set(self.poll_gen.get().wrapping_add(1));
        self.logs.close();
        self.confirm.set(None);
        if let Some(closer) = self.confirm_closer.borrow_mut().take() {
            closer.close();
        }
    }

    pub(super) fn set_error(&self, msg: String) {
        self.error.set(Some(SharedString::from(msg)));
    }

    pub(super) fn set_notice(&self, msg: String) {
        // App 根已通过 bridge_plain 将 notice 转为全局 Toast 并清空该 signal。
        self.notice.set(Some(SharedString::from(msg)));
    }

    fn copy_resource(&self, label: String, value: String) -> nsh_base::ButtonElement {
        let st = self.clone();
        copy_button(
            label,
            move || value.clone(),
            move |tone, msg| match tone {
                Tone::Danger => st.set_error(msg),
                _ => st.set_notice(msg),
            },
        )
    }

    pub(super) fn load_summary(&self, silent: bool, load_active_tab: bool) {
        if !silent {
            self.summary_loading.set(true);
            self.error.set(None);
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let res = api_req::<DockerSummary>("GET", "summary", None).await;
            if !st.alive.get() {
                return;
            }
            if !silent {
                st.summary_loading.set(false);
            }
            match res {
                Ok(data) => {
                    let available = data.available;
                    st.summary.set(Some(data));
                    if available && load_active_tab && (!silent || !st.paused.get()) {
                        let current = st.tab.get_untracked();
                        // 总览轮询只刷新 summary 计数，避免每 8 秒重复拉取 5 个资源列表。
                        if !silent || current != DockerTab::Overview {
                            st.load_tab(current, silent);
                        }
                    }
                    if available && !silent {
                        st.schedule_poll();
                    }
                }
                Err(e) => {
                    if !silent {
                        st.set_error(e.message);
                    }
                }
            }
        });
    }

    pub(super) fn load_tab(&self, tab: DockerTab, silent: bool) {
        if !silent {
            self.tab_loading.set(true);
            self.error.set(None);
        }
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let mut first_err: Option<String> = None;
            let mut record = |err: Option<String>| {
                if first_err.is_none() {
                    first_err = err;
                }
            };
            match tab {
                DockerTab::Overview => {
                    match fetch_items::<ContainerView>("containers").await {
                        Ok(items) if st.alive.get() => {
                            st.containers.set(items);
                            st.containers_loaded.set(true);
                        }
                        Ok(_) => {}
                        Err(e) => record(Some(e.message)),
                    }
                    match fetch_items::<ImageView>("images").await {
                        Ok(items) if st.alive.get() => {
                            st.images.set(items);
                            st.images_loaded.set(true);
                        }
                        Ok(_) => {}
                        Err(e) => record(Some(e.message)),
                    }
                    match fetch_items::<NetworkView>("networks").await {
                        Ok(items) if st.alive.get() => {
                            st.networks.set(items);
                            st.networks_loaded.set(true);
                        }
                        Ok(_) => {}
                        Err(e) => record(Some(e.message)),
                    }
                    match fetch_items::<VolumeView>("volumes").await {
                        Ok(items) if st.alive.get() => {
                            st.volumes.set(items);
                            st.volumes_loaded.set(true);
                        }
                        Ok(_) => {}
                        Err(e) => record(Some(e.message)),
                    }
                    match fetch_items::<ComposeProject>("compose").await {
                        Ok(items) if st.alive.get() => {
                            st.compose_projects.set(items);
                            st.compose_loaded.set(true);
                        }
                        Ok(_) => {}
                        Err(e) => record(Some(e.message)),
                    }
                    if st.alive.get() {
                        st.overview_loaded.set(true);
                    }
                }
                DockerTab::Containers => match fetch_items::<ContainerView>("containers").await {
                    Ok(items) if st.alive.get() => {
                        st.containers.set(items);
                        st.containers_loaded.set(true);
                    }
                    Ok(_) => {}
                    Err(e) => record(Some(e.message)),
                },
                DockerTab::LocalImages => match fetch_items::<ImageView>("images").await {
                    Ok(items) if st.alive.get() => {
                        st.images.set(items);
                        st.images_loaded.set(true);
                    }
                    Ok(_) => {}
                    Err(e) => record(Some(e.message)),
                },
                DockerTab::Networks => match fetch_items::<NetworkView>("networks").await {
                    Ok(items) if st.alive.get() => {
                        st.networks.set(items);
                        st.networks_loaded.set(true);
                    }
                    Ok(_) => {}
                    Err(e) => record(Some(e.message)),
                },
                DockerTab::Volumes => match fetch_items::<VolumeView>("volumes").await {
                    Ok(items) if st.alive.get() => {
                        st.volumes.set(items);
                        st.volumes_loaded.set(true);
                    }
                    Ok(_) => {}
                    Err(e) => record(Some(e.message)),
                },
                DockerTab::Compose => match fetch_items::<ComposeProject>("compose").await {
                    Ok(items) if st.alive.get() => {
                        st.compose_projects.set(items);
                        st.compose_loaded.set(true);
                    }
                    Ok(_) => {}
                    Err(e) => record(Some(e.message)),
                },
                // 以下模块没有后端接口，绝不伪装数据。
                DockerTab::AppStore
                | DockerTab::Websites
                | DockerTab::RemoteImages
                | DockerTab::Registry
                | DockerTab::Settings => {}
            }
            let err = first_err;
            if !st.alive.get() {
                return;
            }
            if !silent {
                st.tab_loading.set(false);
            }
            if let Some(msg) = err
                && !silent
            {
                st.set_error(msg);
            }
        });
    }

    pub(super) fn refresh_all(&self, silent: bool) {
        self.load_summary(silent, true);
    }

    pub(super) fn select_tab(&self, tab: DockerTab) {
        if self.tab.get_untracked() == tab {
            return;
        }
        self.tab.set(tab);
        self.error.set(None);
        let already_loaded = match tab {
            DockerTab::Overview => self.overview_loaded.get_untracked(),
            DockerTab::Containers => self.containers_loaded.get_untracked(),
            DockerTab::LocalImages => self.images_loaded.get_untracked(),
            DockerTab::Networks => self.networks_loaded.get_untracked(),
            DockerTab::Volumes => self.volumes_loaded.get_untracked(),
            DockerTab::Compose => self.compose_loaded.get_untracked(),
            DockerTab::AppStore
            | DockerTab::Websites
            | DockerTab::RemoteImages
            | DockerTab::Registry
            | DockerTab::Settings => true,
        };
        self.load_tab(tab, already_loaded);
        self.schedule_poll();
    }

    pub(super) fn schedule_poll(&self) {
        let token = self.poll_gen.get().wrapping_add(1);
        self.poll_gen.set(token);
        let st = self.clone();
        self.owner.run(move || {
            set_timeout(POLL_INTERVAL, move || {
                if !st.alive.get() || st.poll_gen.get() != token {
                    return;
                }
                let available = st
                    .summary
                    .with_untracked(|s| s.as_ref().is_some_and(|v| v.available));
                if !st.paused.get()
                    && available
                    && !st.busy.get_untracked()
                    && !st.editor.is_open()
                    && !st.logs.is_open()
                {
                    st.load_summary(true, true);
                }
                st.schedule_poll();
            });
        });
    }

    pub(super) fn run_container_action(&self, id: String, action: &'static str) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let st = self.clone();
        let endpoint = format!("containers/{}/action", encode_segment(&id));
        let body = json!({ "action": action });
        crate::spawn_root(self.owner, async move {
            let res = api_req::<ActionMessageData>("POST", &endpoint, Some(&body)).await;
            if !st.alive.get() {
                return;
            }
            st.busy.set(false);
            match res {
                Ok(data) => {
                    let msg = if data.message.trim().is_empty() {
                        t!("docker_ui.action_done")
                    } else {
                        data.message
                    };
                    st.set_notice(msg);
                    st.refresh_all(true);
                }
                Err(e) => st.set_error(e.message),
            }
        });
    }

    pub(super) fn run_compose_action(&self, project: String, action: &'static str, confirm: bool) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let st = self.clone();
        let endpoint = format!("compose/{}/action", encode_segment(&project));
        let body = json!({ "action": action, "confirm": confirm });
        crate::spawn_root(self.owner, async move {
            let res = api_req::<ActionMessageData>("POST", &endpoint, Some(&body)).await;
            if !st.alive.get() {
                return;
            }
            st.busy.set(false);
            match res {
                Ok(data) => {
                    let msg = if data.message.trim().is_empty() {
                        t!("docker_ui.action_done")
                    } else {
                        data.message
                    };
                    st.set_notice(msg);
                    st.refresh_all(true);
                }
                Err(e) => st.set_error(e.message),
            }
        });
    }

    pub(super) fn set_prune_all(&self, enabled: bool) {
        self.prune_all.set(enabled);
    }

    pub(super) fn set_prune_until(&self, value: &'static str) {
        self.prune_until.set(value);
    }

    fn prune_options_suffix(&self) -> String {
        let mut parts = Vec::new();
        if self.prune_all.get_untracked() {
            parts.push(t!("docker_ui.prune_all_short").to_string());
        }
        let until = self.prune_until.get_untracked();
        if !until.is_empty() {
            parts.push(until.to_string());
        }
        if parts.is_empty() {
            String::new()
        } else {
            t!(
                "docker_ui.prune_options_suffix",
                options = parts.join(" · ")
            )
            .to_string()
        }
    }

    /// 危险操作统一走原生确认弹窗：只接受明确的确认动作，其余答案一律不发请求。
    pub(super) fn open_confirm(&self, modal: ConfirmModal) {
        if self.busy.get_untracked() {
            return;
        }
        self.confirm_error.set(None);
        let title = modal.title();
        let mut description = modal.body();
        if modal.is_prune() {
            let suffix = self.prune_options_suffix();
            if !suffix.is_empty() {
                description.push_str(" ");
                description.push_str(&suffix);
            }
        }
        let confirm_label = modal.confirm_label();
        self.confirm.set(Some(modal));
        let shown = alert_dialog()
            .title(title)
            .description(description)
            .cancel("cancel", t!("docker_ui.cancel"))
            .destructive("confirm", confirm_label)
            .close_on_escape(true)
            .show();
        let Some(closer) = shown.closer() else {
            self.confirm.set(None);
            return;
        };
        self.confirm_closer.replace(Some(closer));
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let reply = shown.await;
            st.confirm_closer.borrow_mut().take();
            if !st.alive.get() {
                return;
            }
            if reply.is_ok_and(|answer| answer.action.as_deref() == Some("confirm")) {
                st.execute_confirm();
            } else {
                st.confirm.set(None);
            }
        });
    }

    pub(super) fn open_logs(&self, id: String, short_id: String, name: String) {
        self.logs.open(id, short_id, name);
    }

    pub(super) fn open_create_compose(&self) {
        self.create_name.set(String::new());
        self.create_dir.set("/opt/".to_string());
        self.create_content.set(
            "services:\n  web:\n    image: nginx:latest\n    ports:\n      - \"8080:80\"\n"
                .to_string(),
        );
        self.create_error.set(None);
        self.create_open.set(true);
    }

    pub(super) fn close_create_compose(&self) {
        if !self.create_busy.get_untracked() {
            self.create_open.set(false);
        }
    }

    pub(super) fn submit_create_compose(&self) {
        if self.create_busy.get_untracked() {
            return;
        }
        let name = self.create_name.get_untracked().trim().to_string();
        let dir = self.create_dir.get_untracked().trim().to_string();
        let content = self.create_content.get_untracked();
        if name.is_empty() || dir.is_empty() || content.trim().is_empty() {
            self.create_error.set(Some(SharedString::from(t!(
                "docker_ui.compose_create_required"
            ))));
            return;
        }
        self.create_busy.set(true);
        self.create_error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({"name": name, "dir": dir, "content": content});
            let result = api_req::<ComposeCreateResp>("POST", "compose/create", Some(&body)).await;
            if !st.alive.get() {
                return;
            }
            match result {
                Ok(resp) => {
                    st.create_busy.set(false);
                    st.create_open.set(false);
                    st.set_notice(t!("docker_ui.compose_created", name = resp.name).to_string());
                    st.load_tab(DockerTab::Compose, false);
                    st.load_summary(true, false);
                }
                Err(e) => {
                    st.create_busy.set(false);
                    st.create_error.set(Some(SharedString::from(e.message)));
                }
            }
        });
    }

    pub(super) fn open_pull_image(&self) {
        self.pull_image.set(String::new());
        self.pull_error.set(None);
        self.pull_open.set(true);
    }

    pub(super) fn close_pull_image(&self) {
        if !self.pull_busy.get_untracked() {
            self.pull_open.set(false);
        }
    }

    pub(super) fn submit_pull_image(&self) {
        if self.pull_busy.get_untracked() {
            return;
        }
        let image = self.pull_image.get_untracked().trim().to_string();
        if image.is_empty() {
            self.pull_error
                .set(Some(SharedString::from(t!("docker_ui.pull_required"))));
            return;
        }
        self.pull_busy.set(true);
        self.pull_error.set(None);
        let st = self.clone();
        let image_req = image.clone();
        crate::spawn_root(self.owner, async move {
            let body = json!({"image": image_req});
            let result = api_req::<PullResp>("POST", "images/pull", Some(&body)).await;
            if !st.alive.get() {
                return;
            }
            match result {
                Ok(resp) => {
                    st.pull_busy.set(false);
                    st.pull_open.set(false);
                    let message = if resp.message.trim().is_empty() {
                        t!("docker_ui.pull_done", image = image.clone()).to_string()
                    } else {
                        t!(
                            "docker_ui.pull_done_detail",
                            image = image.clone(),
                            detail = resp.message.trim()
                        )
                        .to_string()
                    };
                    st.set_notice(message);
                    st.load_tab(DockerTab::LocalImages, false);
                    st.load_summary(true, false);
                }
                Err(e) => {
                    st.pull_busy.set(false);
                    st.pull_error.set(Some(SharedString::from(e.message)));
                }
            }
        });
    }

    pub(super) fn open_compose_editor(&self, project: String, config_files: Vec<String>) {
        if config_files.is_empty() {
            return;
        }
        self.editor.open(project, config_files);
    }

    fn execute_confirm(&self) {
        if self.busy.get_untracked() {
            return;
        }
        let Some(action) = self.confirm.get_untracked() else {
            return;
        };
        self.confirm_error.set(None);
        let is_prune = action.is_prune();
        if let ConfirmModal::ComposeRollback { path, backup } = action {
            self.editor.execute_rollback(self.clone(), path, backup);
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let st = self.clone();
        crate::spawn_root(self.owner, async move {
            let res = match action {
                ConfirmModal::ContainerRemove { id, .. } => {
                    let ep = format!("containers/{}/remove", encode_segment(&id));
                    api_req::<ActionMessageData>(
                        "POST",
                        &ep,
                        Some(&json!({ "force": false, "volumes": false, "confirm": true })),
                    )
                    .await
                }
                ConfirmModal::ContainerDisruption { id, action, .. } => {
                    let ep = format!("containers/{}/action", encode_segment(&id));
                    api_req::<ActionMessageData>(
                        "POST",
                        &ep,
                        Some(&json!({"action": action.api_value()})),
                    )
                    .await
                }
                ConfirmModal::ComposeDisruption { project, action } => {
                    let ep = format!("compose/{}/action", encode_segment(&project));
                    api_req::<ActionMessageData>(
                        "POST",
                        &ep,
                        Some(&json!({"action": action.api_value(), "confirm": false})),
                    )
                    .await
                }
                ConfirmModal::ImageRemove { id, .. } => {
                    let ep = format!("images/{}/remove", encode_segment(&id));
                    api_req::<ActionMessageData>(
                        "POST",
                        &ep,
                        Some(&json!({ "force": false, "confirm": true })),
                    )
                    .await
                }
                ConfirmModal::PruneImages => {
                    prune_scope(
                        "images",
                        st.prune_all.get_untracked(),
                        st.prune_until.get_untracked(),
                    )
                    .await
                }
                ConfirmModal::PruneContainers => {
                    prune_scope(
                        "containers",
                        st.prune_all.get_untracked(),
                        st.prune_until.get_untracked(),
                    )
                    .await
                }
                ConfirmModal::NetworkRemove { id, .. } => {
                    let ep = format!("networks/{}/remove", encode_segment(&id));
                    api_req::<ActionMessageData>("POST", &ep, Some(&json!({ "confirm": true })))
                        .await
                }
                ConfirmModal::VolumeRemove { name } => {
                    let ep = format!("volumes/{}/remove", encode_segment(&name));
                    api_req::<ActionMessageData>("POST", &ep, Some(&json!({ "confirm": true })))
                        .await
                }
                ConfirmModal::PruneNetworks => {
                    prune_scope(
                        "networks",
                        st.prune_all.get_untracked(),
                        st.prune_until.get_untracked(),
                    )
                    .await
                }
                ConfirmModal::PruneVolumes => {
                    prune_scope(
                        "volumes",
                        st.prune_all.get_untracked(),
                        st.prune_until.get_untracked(),
                    )
                    .await
                }
                ConfirmModal::PruneBuildCache => {
                    prune_scope(
                        "build_cache",
                        st.prune_all.get_untracked(),
                        st.prune_until.get_untracked(),
                    )
                    .await
                }
                ConfirmModal::ComposeDown { project } => {
                    let ep = format!("compose/{}/action", encode_segment(&project));
                    api_req::<ActionMessageData>(
                        "POST",
                        &ep,
                        Some(&json!({ "action": "down", "confirm": true })),
                    )
                    .await
                }
                ConfirmModal::ComposeRollback { .. } => unreachable!(),
            };
            if !st.alive.get() {
                return;
            }
            st.busy.set(false);
            match res {
                Ok(data) => {
                    st.confirm.set(None);
                    let msg = if data.message.trim().is_empty() {
                        t!("docker_ui.action_done")
                    } else {
                        data.message
                    };
                    let msg = if is_prune && !data.reclaimed.trim().is_empty() {
                        format!(
                            "{} · {}",
                            msg,
                            t!("docker_ui.prune_reclaimed", size = data.reclaimed)
                        )
                    } else {
                        msg
                    };
                    st.set_notice(msg);
                    st.refresh_all(true);
                    if is_prune && st.tab.get_untracked() == DockerTab::Overview {
                        st.load_tab(DockerTab::Overview, true);
                    }
                }
                Err(e) => {
                    st.confirm.set(None);
                    st.confirm_error.set(Some(SharedString::from(e.message)));
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 视图渲染
// ---------------------------------------------------------------------------

fn status_bar(state: DockerState) -> View {
    let summary = state.summary;
    let loading = state.summary_loading;
    let busy = state.busy;
    let refresh_st = state.clone();

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .px(px(16.0))
        .py(px(12.0))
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
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(status_badge(
                            move || {
                                let ver = summary
                                    .get()
                                    .and_then(|s| s.server_version)
                                    .filter(|v| !v.trim().is_empty())
                                    .unwrap_or_else(|| t!("common.unknown"));
                                t!("docker_ui.version_docker", ver = ver)
                            },
                            move || {
                                if summary
                                    .get()
                                    .and_then(|s| s.server_version)
                                    .is_some_and(|v| !v.trim().is_empty())
                                {
                                    Tone::Success
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                let ver = summary
                                    .get()
                                    .and_then(|s| s.compose_version)
                                    .filter(|v| !v.trim().is_empty())
                                    .unwrap_or_else(|| t!("docker_ui.compose_not_installed"));
                                t!("docker_ui.version_compose", ver = ver)
                            },
                            move || {
                                if summary
                                    .get()
                                    .and_then(|s| s.compose_version)
                                    .is_some_and(|v| !v.trim().is_empty())
                                {
                                    Tone::Info
                                } else {
                                    Tone::Muted
                                }
                            },
                        ))
                        .child(status_badge(
                            move || {
                                let (running, total) = summary
                                    .get()
                                    .map(|s| (s.containers.running, s.containers.total))
                                    .unwrap_or((0, 0));
                                t!(
                                    "docker_ui.stat_containers",
                                    running = running,
                                    total = total
                                )
                            },
                            move || {
                                let (running, total) = summary
                                    .get()
                                    .map(|s| (s.containers.running, s.containers.total))
                                    .unwrap_or((0, 0));
                                if total == 0 || running == 0 {
                                    Tone::Muted
                                } else if running == total {
                                    Tone::Success
                                } else {
                                    Tone::Warning
                                }
                            },
                        ))
                        .child(when(
                            move || summary.get().is_some_and(|s| s.containers.paused > 0),
                            move || {
                                status_badge(
                                    move || {
                                        format!(
                                            "{} {}",
                                            t!("docker_ui.state_paused"),
                                            summary.get().map_or(0, |s| s.containers.paused)
                                        )
                                    },
                                    || Tone::Warning,
                                )
                            },
                        ))
                        .child(when(
                            move || summary.get().is_some_and(|s| s.containers.stopped > 0),
                            move || {
                                status_badge(
                                    move || {
                                        format!(
                                            "{} {}",
                                            t!("docker_ui.state_exited"),
                                            summary.get().map_or(0, |s| s.containers.stopped)
                                        )
                                    },
                                    || Tone::Danger,
                                )
                            },
                        ))
                        .child(status_badge(
                            move || {
                                let total = summary.get().map(|s| s.images.total).unwrap_or(0);
                                t!("docker_ui.stat_images", total = total)
                            },
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            move || {
                                let total = summary.get().map(|s| s.volumes.total).unwrap_or(0);
                                t!("docker_ui.stat_volumes", total = total)
                            },
                            || Tone::Info,
                        ))
                        .child(status_badge(
                            move || {
                                let total = summary.get().map(|s| s.networks.total).unwrap_or(0);
                                t!("docker_ui.stat_networks", total = total)
                            },
                            || Tone::Info,
                        ))
                        .child(when(
                            move || busy.get(),
                            || status_badge(t!("system4_processing"), || Tone::Warning),
                        )),
                )
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("docker_ui.refreshing")
                        } else {
                            t!("docker_ui.refresh")
                        }
                    },
                    move || loading.get() || busy.get(),
                    move || refresh_st.refresh_all(false),
                )),
        )
}

/// 顶部快捷入口：只保留有真实能力的跳转动作，无空壳占位页。
fn quick_actions(state: DockerState) -> View {
    let st_containers = state.clone();
    let st_compose = state.clone();
    let st_images = state;
    let row = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(small_btn(
            t!("docker_ui.action_container_manage"),
            || false,
            move || st_containers.select_tab(DockerTab::Containers),
        ))
        .child(small_btn(
            t!("docker_ui.action_compose_manage"),
            || false,
            move || st_compose.select_tab(DockerTab::Compose),
        ))
        .child(small_btn(
            t!("docker_ui.tab_local_images"),
            || false,
            move || st_images.select_tab(DockerTab::LocalImages),
        ))
        .child(small_btn(
            t!("nav.apps"),
            || false,
            || crate::navigate("apps"),
        ))
        .child(small_btn(
            t!("nav.website"),
            || false,
            || crate::navigate("website"),
        ));
    card()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            text(t!("docker_ui.quick_actions_label"))
                .flex_none()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(row)
}

fn tab_chips(state: DockerState, panel_ref: ElementRef) -> impl IntoElement {
    let tab_sig = state.tab;
    let items: [(DockerTab, &'static str); 6] = [
        (DockerTab::Overview, "docker_ui.tab_overview"),
        (DockerTab::Containers, "docker_ui.tab_containers"),
        (DockerTab::Compose, "docker_ui.tab_compose"),
        (DockerTab::LocalImages, "docker_ui.tab_local_images"),
        (DockerTab::Networks, "docker_ui.tab_networks"),
        (DockerTab::Volumes, "docker_ui.tab_volumes"),
    ];
    module_tabs(
        t!("docker_ui.tabs_label"),
        panel_ref,
        items
            .into_iter()
            .map(|(target, key)| ModuleTab::new(target, t!(key))),
        move || Some(tab_sig.get()),
        move |target| state.select_tab(target),
    )
}

fn unavailable_card(state: DockerState) -> View {
    let summary = state.summary;
    let loading = state.summary_loading;
    let retry_st = state.clone();
    view()
        .w_full()
        .flex_1()
        .flex_col()
        .items_center()
        .justify_center()
        .py(px(40.0))
        .child(
            card()
                .w(move || px(540.0_f32.min((window().width.0 - 32.0).max(260.0))))
                .max_w_full()
                .overflow_hidden()
                .items_start()
                .gap(px(14.0))
                .child(
                    text(t!("docker_ui.unavailable_title"))
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(inline_alert(
                    move || {
                        let msg = summary.get().map(|s| s.message).unwrap_or_default();
                        if msg.trim().is_empty() {
                            t!("docker_ui.err_unavailable")
                        } else {
                            msg
                        }
                    },
                    || Tone::Warning,
                ))
                .child(
                    text(t!("docker_ui.unavailable_hint"))
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    view()
                        .w_full()
                        .flex_row()
                        .justify_end()
                        .child(button_primary(t!("docker_ui.redetect"), move || {
                            if !loading.get_untracked() {
                                retry_st.load_summary(false, true);
                            }
                        })),
                ),
        )
}

fn banners(state: DockerState) -> View {
    let error = state.error;
    let confirm_error = state.confirm_error;
    view()
        .w_full()
        .flex_col()
        .gap(px(8.0))
        .child(when(
            move || error.with(Option::is_some),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .min_w(px(0.0))
                    .gap(px(8.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(inline_alert(
                                move || error.get().map(|s| s.to_string()).unwrap_or_default(),
                                || Tone::Danger,
                            )),
                    )
                    .child(small_btn(
                        t!("docker_ui.close"),
                        || false,
                        move || {
                            error.set(None);
                        },
                    ))
            },
        ))
        .child(when(
            move || confirm_error.with(Option::is_some),
            move || {
                view()
                    .w_full()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .min_w(px(0.0))
                    .gap(px(8.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(inline_alert(
                                move || {
                                    confirm_error
                                        .get()
                                        .map(|msg| msg.to_string())
                                        .unwrap_or_default()
                                },
                                || Tone::Danger,
                            )),
                    )
                    .child(small_btn(
                        t!("docker_ui.close"),
                        || false,
                        move || {
                            confirm_error.set(None);
                        },
                    ))
            },
        ))
}

/// 独立挂载时，页面自身拥有会话；经典与桌面布局使用 App 传入的状态。
#[allow(dead_code)]
pub fn page() -> View {
    let state = DockerState::new();
    let session = state.clone();
    cleanup(move || session.reset());
    page_with_state(state)
}

pub(crate) fn page_with_state(state: DockerState) -> View {
    state.ensure_started();
    state.set_paused(false);
    let mounted = state.clone();
    cleanup(move || mounted.set_paused(true));

    let summary = state.summary;
    let summary_loading = state.summary_loading;
    let tab = state.tab;
    let st_body = state.clone();
    let st_unavail = state.clone();
    let st_bar = state.clone();
    let st_banners = state.clone();
    let st_editor = state.clone();
    let st_logs = state.clone();
    let st_create = state.clone();
    let st_pull = state.clone();

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(page_shell(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(12.0))
                .child(banners(st_banners))
                .child(when(
                    move || summary.get().is_some_and(|s| s.available),
                    move || {
                        let panel_ref = element_ref();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(12.0))
                            .child(status_bar(st_bar.clone()))
                            .child(quick_actions(st_body.clone()))
                            .child(tab_chips(st_body.clone(), panel_ref))
                            .child({
                                let body = st_body.clone();
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .role(AccessibilityRole::TabPanel)
                                    .element_ref(&panel_ref)
                                    .child(dynamic(move || match tab.get() {
                                        DockerTab::Overview => {
                                            overview::overview_view(body.clone()).into_element()
                                        }
                                        DockerTab::AppStore
                                        | DockerTab::Websites
                                        | DockerTab::RemoteImages
                                        | DockerTab::Registry => {
                                            overview::unsupported_view(body.clone(), tab.get())
                                                .into_element()
                                        }
                                        DockerTab::Containers => {
                                            containers::tab_view(body.clone()).into_element()
                                        }
                                        DockerTab::LocalImages => {
                                            resources::images_view(body.clone()).into_element()
                                        }
                                        DockerTab::Compose => {
                                            compose::tab_view(body.clone()).into_element()
                                        }
                                        DockerTab::Networks => {
                                            resources::networks_view(body.clone()).into_element()
                                        }
                                        DockerTab::Volumes => {
                                            resources::volumes_view(body.clone()).into_element()
                                        }
                                        DockerTab::Settings => {
                                            overview::settings_view(body.clone()).into_element()
                                        }
                                    }))
                            })
                    },
                ))
                .child(dynamic(move || {
                    let sum = summary.get();
                    match sum {
                        None => {
                            if summary_loading.get() {
                                view()
                                    .py(px(24.0))
                                    .child(
                                        text(t!("docker_ui.loading"))
                                            .text_size(px(13.0))
                                            .text_color(move || theme().muted_foreground),
                                    )
                                    .into_element()
                            } else {
                                view().into_element()
                            }
                        }
                        Some(s) if !s.available => {
                            unavailable_card(st_unavail.clone()).into_element()
                        }
                        Some(_) => view().into_element(),
                    }
                })),
        ))
        .child(compose::editor_overlay(st_editor))
        .child(logs::overlay(st_logs))
        .child(compose::create_overlay(st_create))
        .child(resources::pull_overlay(st_pull))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remount_keeps_compose_draft_and_does_not_restart_loading() {
        crate::with_page_owner(|| {
            let state = DockerState::new();
            let (page, _) = nsh_core::element::create_root(|| page_with_state(state.clone()));
            state.summary.set(Some(DockerSummary {
                available: true,
                ..Default::default()
            }));
            state.summary_loading.set(false);
            state.select_tab(DockerTab::Compose);
            state.open_create_compose();
            state.create_content.set("services: {}".to_owned());
            page.dispose();
            assert!(state.paused.get());
            let (page, _) = nsh_core::element::create_root(|| page_with_state(state.clone()));
            assert!(!state.paused.get());
            assert!(!state.summary_loading.get_untracked());
            assert_eq!(state.tab.get_untracked(), DockerTab::Compose);
            assert!(state.create_open.get_untracked());
            assert_eq!(state.create_content.get_untracked(), "services: {}");
            state.open_logs("abc".into(), "abc".into(), "app".into());
            page.dispose();
            state.reset();
            assert!(!state.logs.is_open());
        });
    }
}
