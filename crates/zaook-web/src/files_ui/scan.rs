use super::*;
use std::{collections::BTreeMap, rc::Rc, time::Duration};

use nsh_base::{SliderValue, progress, slider, tab, tabs};
use nsh_core::{LiveRegion, geometry::Axis};

const SCAN_ROOT_KEY: &str = "zaook.files.scan_root";
const TREEMAP_NODE_BUDGET: usize = 240;
const TREEMAP_COMPACT_WIDTH: f32 = 560.0;
const ZOOM_MIN: f32 = 1.0;
const ZOOM_MAX: f32 = 3.0;
const ZOOM_STEP: f32 = 0.25;
const SELECTED_PREVIEW_LIMIT: usize = 8;
const TRANSITION_MS: f32 = 160.0;

fn motion_duration() -> impl IntoReactive<f32> {
    move || if reduce_motion() { 0.0 } else { TRANSITION_MS }
}

fn show_treemap_hint(width: f32) -> bool {
    width >= TREEMAP_COMPACT_WIDTH
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Idle,
    Starting,
    Running,
    Done,
    Cancelled,
    Failed,
}

impl Phase {
    fn label(self) -> String {
        match self {
            Self::Idle => nsh_core::t!("files_ui.idle"),
            Self::Starting => nsh_core::t!("files_ui.starting"),
            Self::Running => nsh_core::t!("files_ui.running"),
            Self::Done => nsh_core::t!("files_ui.done"),
            Self::Cancelled => nsh_core::t!("files_ui.cancelled"),
            Self::Failed => nsh_core::t!("files_ui.failed"),
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::Idle | Self::Cancelled => Tone::Muted,
            Self::Starting | Self::Running => Tone::Warning,
            Self::Done => Tone::Success,
            Self::Failed => Tone::Danger,
        }
    }
}

#[derive(Deserialize)]
struct Started {
    scan_id: String,
    path: String,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Status {
    scan_id: String,
    state: Phase,
    scanned_files: u64,
    scanned_dirs: u64,
    scanned_bytes: u64,
    elapsed_ms: u64,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Disk,
    Apparent,
    Files,
}

impl Metric {
    fn label(self) -> String {
        match self {
            Self::Disk => nsh_core::t!("files_ui.metric_disk"),
            Self::Apparent => nsh_core::t!("files_ui.metric_apparent"),
            Self::Files => nsh_core::t!("files_ui.metric_files"),
        }
    }

    fn value(self, node: &Node) -> u64 {
        match self {
            Self::Disk => node.size,
            Self::Apparent => node.apparent,
            Self::Files => node.files,
        }
    }

    fn report_total(self, report: &Report) -> u64 {
        match self {
            Self::Disk => report.total_allocated,
            Self::Apparent => report.total_apparent,
            Self::Files => report.files,
        }
    }

    fn weight(self, node: &Node) -> u64 {
        match self {
            Self::Disk => node.size,
            Self::Apparent => node.apparent,
            Self::Files => node.files.max(1),
        }
    }

    fn format_value(self, value: u64) -> String {
        match self {
            Self::Disk | Self::Apparent => fmt_bytes(value),
            Self::Files => nsh_core::t!("files_ui.node_files", count = value),
        }
    }
}

#[derive(PartialEq, Deserialize)]
struct Node {
    name: String,
    path: String,
    size: u64,
    apparent: u64,
    #[serde(default)]
    files: u64,
    is_dir: bool,
    children: Vec<Node>,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Rank {
    path: String,
    #[serde(alias = "allocated")]
    size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanTab {
    Overview,
    Cleanup,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InfoTab {
    Detail,
    Selected,
}

#[derive(PartialEq, Deserialize)]
pub(super) struct Report {
    scan_id: String,
    root: String,
    state: Phase,
    total_allocated: u64,
    total_apparent: u64,
    files: u64,
    dirs: u64,
    symlinks: u64,
    hardlinks_deduped: u64,
    errors: u64,
    elapsed_ms: u64,
    tree: Node,
    largest_files: Vec<Rank>,
    largest_dirs: Vec<Rank>,
    #[serde(default)]
    pub(super) cleanup_groups: Vec<cleanup::CleanupGroup>,
    #[serde(default)]
    error_paths: Vec<String>,
}

#[derive(Clone, Copy)]
pub(super) struct Scan {
    owner: Owner,
    root: Signal<String>,
    phase: Signal<Phase>,
    id: Signal<String>,
    progress: Signal<Option<Status>>,
    cancelling: Signal<bool>,
    error: Signal<Option<String>>,
    report: Signal<Option<Rc<Report>>>,
    pub(super) pending: Signal<BTreeMap<String, u64>>,
    pub(super) bin: Signal<Option<Rc<cleanup::Inventory>>>,
    metric: Signal<Metric>,
    tab: Signal<ScanTab>,
    focus_path: Signal<String>,
    selected_path: Signal<Option<String>>,
    depth: Signal<u8>,
    zoom: Signal<f32>,
    zoom_center: Signal<(f32, f32)>,
    info_tab: Signal<InfoTab>,
    canvas_focused: Signal<bool>,
    canvas_ref: ElementRef,
    layout: Memo<Rc<Vec<VisibleNode>>>,
}

impl Scan {
    pub fn new(owner: Owner) -> Self {
        let saved_root = crate::desktop_ui::load_flag(SCAN_ROOT_KEY)
            .filter(|p| p.starts_with('/'))
            .unwrap_or_else(|| "/".into());
        let report: Signal<Option<Rc<Report>>> = signal(None);
        let focus_path = signal(String::new());
        let metric = signal(Metric::Disk);
        let depth = signal(3);
        let (r, f, m, d) = (report, focus_path, metric, depth);
        // One published treemap layout for both drawing and keyboard navigation.
        // Selection and zoom never touch these inputs, so they never re-aggregate.
        let layout = computed(move || {
            let Some(report) = r.get() else {
                return Rc::new(Vec::new());
            };
            let focus_node = resolve_focus_node(&report, &f.get());
            Rc::new(visible_layout(
                focus_node,
                m.get(),
                d.get(),
                TREEMAP_NODE_BUDGET,
            ))
        });
        Self {
            owner,
            root: signal(saved_root),
            phase: signal(Phase::Idle),
            id: signal(String::new()),
            progress: signal(None),
            cancelling: signal(false),
            error: signal(None),
            report,
            pending: signal(BTreeMap::new()),
            bin: signal(None),
            metric,
            tab: signal(ScanTab::Overview),
            focus_path,
            selected_path: signal(None),
            depth,
            zoom: signal(ZOOM_MIN),
            zoom_center: signal((0.5, 0.5)),
            info_tab: signal(InfoTab::Detail),
            canvas_focused: signal(false),
            canvas_ref: element_ref(),
            layout,
        }
    }

    pub fn invalidate(self) {
        self.focus_path.set(String::new());
        self.selected_path.set(None);
        self.depth.set(3);
        self.zoom.set(ZOOM_MIN);
        self.zoom_center.set((0.5, 0.5));
        self.info_tab.set(InfoTab::Detail);
        self.canvas_focused.set(false);
        if self.report.with_untracked(Option::is_some) {
            self.report.set(None);
            self.progress.set(None);
            self.pending.set(BTreeMap::new());
            self.tab.set(ScanTab::Overview);
            self.phase.set(Phase::Idle);
        }
        self.id.set(String::new());
    }

    fn active_scan(self, id: &str) -> bool {
        self.phase.with_untracked(|phase| *phase == Phase::Running)
            && self.id.with_untracked(|current| current == id)
    }

    pub(super) fn report_id(self) -> Option<String> {
        self.report
            .with_untracked(|report| report.as_ref().map(|r| r.scan_id.clone()))
    }

    fn enter_focus(self, path: String) {
        self.focus_path.set(path);
        self.selected_path.set(None);
        self.zoom.set(ZOOM_MIN);
        self.zoom_center.set((0.5, 0.5));
    }

    fn set_zoom(self, next: f32) {
        let clamped = next.clamp(ZOOM_MIN, ZOOM_MAX);
        if clamped <= ZOOM_MIN + 0.001 {
            self.zoom.set(ZOOM_MIN);
            self.zoom_center.set((0.5, 0.5));
        } else {
            self.zoom.set(clamped);
        }
    }

    fn step_zoom(self, delta: f32) {
        self.set_zoom(self.zoom.get_untracked() + delta);
    }

    fn reset_zoom(self) {
        self.zoom.set(ZOOM_MIN);
        self.zoom_center.set((0.5, 0.5));
    }

    fn active(self) -> bool {
        matches!(self.phase.get(), Phase::Starting | Phase::Running)
    }

    fn fail(self, detail: String) {
        self.phase.set(Phase::Failed);
        self.error
            .set(Some(nsh_core::t!("files_ui.scan_error", detail = detail)));
    }

    fn start(self) {
        if self.active() {
            return;
        }
        let path = self.root.get_untracked();
        if !path.starts_with('/') {
            self.error.set(Some(nsh_core::t!("files_ui.absolute")));
            return;
        }
        self.invalidate();
        self.phase.set(Phase::Starting);
        self.progress.set(None);
        self.error.set(None);
        self.cancelling.set(false);
        crate::spawn_root(self.owner, async move {
            match request::<Started>("POST", "scan/start", Some(&json!({"path": path}))).await {
                Ok(start) => {
                    crate::desktop_ui::save_flag(SCAN_ROOT_KEY, &start.path);
                    self.root.set(start.path);
                    self.id.set(start.scan_id.clone());
                    self.phase.set(Phase::Running);
                    self.poll(start.scan_id);
                }
                Err(e) => self.fail(e),
            }
        });
    }

    fn cancel(self) {
        if self.phase.get_untracked() != Phase::Running || self.cancelling.get_untracked() {
            return;
        }
        self.cancelling.set(true);
        let id = self.id.get_untracked();
        crate::spawn_root(self.owner, async move {
            let result = request::<crate::ops_ui::OkResult>(
                "POST",
                "scan/cancel",
                Some(&json!({"scan_id":id})),
            )
            .await;
            // 取消与正常完成可能交错，以 status 报告的终态为准。
            if self.phase.get_untracked() != Phase::Running || self.id.get_untracked() != id {
                return;
            }
            let detail = match result {
                Ok(reply) if reply.ok => return,
                Ok(_) => nsh_core::t!("files_ui.scan_invalid"),
                Err(e) => e,
            };
            self.cancelling.set(false);
            self.error
                .set(Some(nsh_core::t!("files_ui.cancel_error", detail = detail)));
        });
    }

    // 一个请求返回后才安排下一次，避免慢扫描产生重叠请求。
    fn poll(self, id: String) {
        self.owner.run(move || {
            set_timeout(Duration::from_millis(600), move || {
                crate::spawn_root(self.owner, async move {
                    let query = encode(&id);
                    if !self.active_scan(&id) {
                        return;
                    }
                    let status =
                        match request::<Status>("GET", &format!("scan/status?id={query}"), None)
                            .await
                        {
                            Ok(status) if status.scan_id == id => status,
                            Ok(_) => return self.fail(nsh_core::t!("files_ui.scan_invalid")),
                            Err(e) => return self.fail(e),
                        };
                    if !self.active_scan(&id) {
                        return;
                    }
                    let phase = status.state;
                    let error = status.error.clone();
                    self.progress.set(Some(status));
                    match phase {
                        Phase::Running => self.poll(id),
                        Phase::Cancelled => {
                            self.phase.set(Phase::Cancelled);
                            self.error.set(None);
                        }
                        Phase::Done => {
                            self.cancelling.set(true);
                            match request::<Report>("GET", &format!("scan/result?id={query}"), None)
                                .await
                            {
                                Ok(report)
                                    if report.scan_id == id && report.state == Phase::Done =>
                                {
                                    self.report.set(Some(Rc::new(report)));
                                    self.phase.set(Phase::Done);
                                    self.error.set(None);
                                }
                                Ok(_) => self.fail(nsh_core::t!("files_ui.scan_invalid")),
                                Err(e) => self.fail(e),
                            }
                        }
                        _ => self.fail(error.unwrap_or_else(|| nsh_core::t!("files_ui.failed"))),
                    }
                });
            });
        });
    }
}

fn find_node<'a>(node: &'a Node, target: &str) -> Option<&'a Node> {
    if node.path == target {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_node(child, target) {
            return Some(found);
        }
    }
    None
}

fn resolve_focus_node<'a>(report: &'a Report, focus_path: &str) -> &'a Node {
    if focus_path.is_empty() || focus_path == report.tree.path {
        return &report.tree;
    }
    find_node(&report.tree, focus_path)
        .filter(|n| n.is_dir)
        .unwrap_or(&report.tree)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BreadcrumbSegment {
    label: String,
    focus_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CollapsedBreadcrumbs {
    leading: Vec<BreadcrumbSegment>,
    hidden: Vec<BreadcrumbSegment>,
    trailing: Vec<BreadcrumbSegment>,
}

fn normalize_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

fn breadcrumb_segments(root: &str, focus_path: &str) -> Vec<BreadcrumbSegment> {
    let root_norm = normalize_path(root);
    let root_label = if root_norm == "/" {
        "/".to_string()
    } else {
        root_norm
            .rsplit('/')
            .next()
            .unwrap_or(root_norm)
            .to_string()
    };
    let root_seg = BreadcrumbSegment {
        label: root_label,
        focus_path: String::new(),
    };
    let mut segments = vec![root_seg];
    if focus_path.is_empty() {
        return segments;
    }
    let focus_norm = normalize_path(focus_path);
    if focus_norm == root_norm {
        return segments;
    }
    let relative_part = if root_norm == "/" {
        focus_norm.strip_prefix('/')
    } else {
        focus_norm
            .strip_prefix(root_norm)
            .and_then(|rest| rest.strip_prefix('/'))
    };
    let Some(rest) = relative_part else {
        return segments;
    };
    let mut current = if root_norm == "/" {
        String::new()
    } else {
        root_norm.to_string()
    };
    for part in rest.split('/').filter(|s| !s.is_empty()) {
        current.push('/');
        current.push_str(part);
        segments.push(BreadcrumbSegment {
            label: part.to_string(),
            focus_path: current.clone(),
        });
    }
    segments
}

fn collapse_breadcrumbs(segments: &[BreadcrumbSegment]) -> CollapsedBreadcrumbs {
    if segments.len() <= 4 {
        CollapsedBreadcrumbs {
            leading: segments.to_vec(),
            hidden: Vec::new(),
            trailing: Vec::new(),
        }
    } else {
        CollapsedBreadcrumbs {
            leading: segments[..1].to_vec(),
            hidden: segments[1..segments.len() - 2].to_vec(),
            trailing: segments[segments.len() - 2..].to_vec(),
        }
    }
}

fn zoomed_canvas_rect(zoom: f32, center: (f32, f32)) -> Rect {
    let z = zoom.clamp(ZOOM_MIN, ZOOM_MAX);
    let cx = center.0.clamp(0.0, 1.0);
    let cy = center.1.clamp(0.0, 1.0);
    let min_offset = 1.0 - z;
    let x = (cx - cx * z).clamp(min_offset, 0.0);
    let y = (cy - cy * z).clamp(min_offset, 0.0);
    Rect { x, y, w: z, h: z }
}

fn sorted_children(node: &Node, metric: Metric) -> Vec<&Node> {
    let mut sorted: Vec<&Node> = node.children.iter().collect();
    sorted.sort_by(|a, b| {
        metric
            .weight(b)
            .cmp(&metric.weight(a))
            .then_with(|| metric.value(b).cmp(&metric.value(a)))
            .then_with(|| a.name.cmp(&b.name))
    });
    sorted
}

#[derive(Clone, Debug, PartialEq)]
struct VisibleNode {
    path: String,
    name: String,
    size: u64,
    value: u64,
    is_dir: bool,
    depth: usize,
    leaf: bool,
    /// Fraction of the whole canvas, used for zoom center and navigation.
    rect: Rect,
    /// Fraction of the parent tile, used for nested drawing.
    local_rect: Rect,
}

#[allow(clippy::too_many_arguments)]
fn visible_layout_rec(
    node: &Node,
    abs_rect: Rect,
    local_rect: Rect,
    cur_depth: usize,
    max_depth: usize,
    metric: Metric,
    remaining: &mut usize,
    out: &mut Vec<VisibleNode>,
) {
    *remaining -= 1;
    let index = out.len();
    out.push(VisibleNode {
        path: node.path.clone(),
        name: node.name.clone(),
        size: node.size,
        value: metric.value(node),
        is_dir: node.is_dir,
        depth: cur_depth,
        leaf: true,
        rect: abs_rect,
        local_rect,
    });
    if node.is_dir && !node.children.is_empty() && cur_depth < max_depth && *remaining > 0 {
        let sorted = sorted_children(node, metric);
        let total = sorted
            .iter()
            .map(|c| metric.weight(c) as f64)
            .sum::<f64>()
            .max(metric.weight(node) as f64)
            .max(1.0);
        let mut offset = 0.0;
        for child in sorted {
            if *remaining == 0 {
                break;
            }
            let w = metric.weight(child);
            if w == 0 {
                continue;
            }
            let fraction = (w as f64 / total) as f32;
            let (child_local, child_abs) = if cur_depth % 2 == 0 {
                (
                    Rect {
                        x: offset,
                        y: 0.0,
                        w: fraction,
                        h: 1.0,
                    },
                    Rect {
                        x: abs_rect.x + offset * abs_rect.w,
                        y: abs_rect.y,
                        w: fraction * abs_rect.w,
                        h: abs_rect.h,
                    },
                )
            } else {
                (
                    Rect {
                        x: 0.0,
                        y: offset,
                        w: 1.0,
                        h: fraction,
                    },
                    Rect {
                        x: abs_rect.x,
                        y: abs_rect.y + offset * abs_rect.h,
                        w: abs_rect.w,
                        h: fraction * abs_rect.h,
                    },
                )
            };
            visible_layout_rec(
                child,
                child_abs,
                child_local,
                cur_depth + 1,
                max_depth,
                metric,
                remaining,
                out,
            );
            offset += fraction;
        }
        if out.len() > index + 1 {
            out[index].leaf = false;
        }
    }
}

/// The single pre-order geometry of the focused subtree, root at index 0.
fn visible_layout(
    focus_node: &Node,
    metric: Metric,
    max_depth: u8,
    budget: usize,
) -> Vec<VisibleNode> {
    if budget == 0 {
        return Vec::new();
    }
    let unit = Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    let mut remaining = budget;
    let mut out = Vec::new();
    visible_layout_rec(
        focus_node,
        unit,
        unit,
        0,
        max_depth.clamp(1, 3) as usize,
        metric,
        &mut remaining,
        &mut out,
    );
    out
}

fn navigable(layout: &[VisibleNode]) -> &[VisibleNode] {
    if layout.len() > 1 {
        &layout[1..]
    } else {
        layout
    }
}

fn step_selection(nodes: &[VisibleNode], current: Option<&str>, delta: isize) -> Option<String> {
    if nodes.is_empty() {
        return None;
    }
    let len = nodes.len() as isize;
    let next_idx = match current.and_then(|cur| nodes.iter().position(|n| n.path == cur)) {
        Some(idx) => (idx as isize + delta).rem_euclid(len) as usize,
        None if delta >= 0 => 0,
        None => nodes.len() - 1,
    };
    Some(nodes[next_idx].path.clone())
}

fn controls(s: Scan) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(
            row()
                .w_full()
                .flex_wrap()
                .child(
                    view().flex_1().min_w(px(140.0)).child(
                        text_field(nsh_core::t!("files_ui.root"), s.root, move |v| {
                            s.root.set(v)
                        })
                        .disabled(move || s.active())
                        .on_submit(move |_: &str| s.start()),
                    ),
                )
                .child(button_primary_state(
                    nsh_core::t!("files_ui.start"),
                    move || s.active(),
                    move || s.start(),
                ))
                .child(button_secondary_state(
                    nsh_core::t!("files_ui.stop"),
                    move || s.phase.get() != Phase::Running || s.cancelling.get(),
                    move || s.cancel(),
                ))
                // Only the phase is a live region: counts change too quickly
                // to announce, but stay readable right beside the bar.
                .child(
                    status_badge(move || s.phase.get().label(), move || s.phase.get().tone())
                        .role(AccessibilityRole::Status)
                        .accessibility_live_region(move || LiveRegion::Polite),
                ),
        )
        .child(when(
            move || s.active(),
            move || {
                row()
                    .w_full()
                    .min_w(px(0.0))
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        progress()
                            .indeterminate(true)
                            .accessibility_label(nsh_core::t!("files_ui.scan_progress_label"))
                            .track_class("bg-border")
                            .indicator_class("bg-primary")
                            .track_style(|st| {
                                st.h(px(6.0))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .rounded_full()
                                    .overflow_hidden()
                            })
                            .indicator_style(move |st| {
                                st.h_full()
                                    .w(px(64.0))
                                    .rounded_full()
                                    .bg(move || theme().primary)
                            }),
                    )
            },
        ))
        .child(when(
            move || s.progress.with(Option::is_some),
            move || {
                hint(move || {
                    s.progress.with(|status| {
                        status
                            .as_ref()
                            .map(|v| {
                                nsh_core::t!(
                                    "files_ui.progress",
                                    files = v.scanned_files,
                                    dirs = v.scanned_dirs,
                                    size = fmt_bytes(v.scanned_bytes),
                                    ms = v.elapsed_ms
                                )
                            })
                            .unwrap_or_default()
                    })
                })
            },
        ))
        .child(errors(s.error))
}

fn statistics(report: &Report) -> View {
    let items = [
        (
            nsh_core::t!("files_ui.allocated"),
            fmt_bytes(report.total_allocated),
        ),
        (
            nsh_core::t!("files_ui.apparent"),
            fmt_bytes(report.total_apparent),
        ),
        (
            nsh_core::t!("files_ui.files_count"),
            report.files.to_string(),
        ),
        (nsh_core::t!("files_ui.dirs_count"), report.dirs.to_string()),
        (
            nsh_core::t!("files_ui.symlinks"),
            report.symlinks.to_string(),
        ),
        (
            nsh_core::t!("files_ui.dedup"),
            report.hardlinks_deduped.to_string(),
        ),
        (nsh_core::t!("files_ui.errors"), report.errors.to_string()),
        (
            nsh_core::t!("files_ui.elapsed"),
            nsh_core::t!("files_ui.ms", ms = report.elapsed_ms),
        ),
    ];
    row()
        .w_full()
        .flex_wrap()
        .children(items.into_iter().map(|(key, value)| {
            card()
                .flex_1()
                .min_w(px(116.0))
                .gap(px(4.0))
                .px(px(12.0))
                .py(px(10.0))
                .child(hint(key))
                .child(heading(value))
        }))
}

// 树图使用主题的 12 个语义色，按名称哈希分色，明暗主题自动适配。
const TILE_PALETTE: [&str; 12] = [
    "primary",
    "folder",
    "file-code",
    "file-image",
    "file-video",
    "file-audio",
    "file-archive",
    "file-pdf",
    "file-text",
    "success",
    "warning",
    "destructive",
];

fn tile_color(token: &'static str) -> AdaptiveColor {
    theme().color(token).unwrap_or(theme().primary)
}

// 坐标是相对于各自父矩形的比例。被后端裁掉的部分保留父节点底色。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Clone)]
struct TileCtx {
    scan: Scan,
    hover_path: Signal<Option<String>>,
    focus_root_path: Rc<str>,
    metric: Metric,
}

fn node_info(path: &str, metric: Metric, value: u64, total: u64) -> String {
    let pct = if total == 0 {
        0.0
    } else {
        (value as f64 / total as f64) * 100.0
    };
    let formatted = metric.format_value(value);
    match metric {
        Metric::Disk | Metric::Apparent => {
            let label = metric.label();
            format!("{path} · {label} {formatted} ({pct:.1}%)")
        }
        Metric::Files => format!("{path} · {formatted} ({pct:.1}%)"),
    }
}

fn metric_chip(s: Scan, target: Metric) -> impl IntoElement {
    let label = target.label();
    let active = move || s.metric.get() == target;
    button()
        .h(px(30.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(999.0))
        .bg(move || {
            if active() {
                theme().primary
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|s| s.opacity(0.9))
        .accessibility_label(label.clone())
        .on_press(move || s.metric.set(target))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn metric_bar(s: Scan) -> View {
    row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(metric_chip(s, Metric::Disk))
        .child(metric_chip(s, Metric::Apparent))
        .child(metric_chip(s, Metric::Files))
}

fn info_tab_chip(
    s: Scan,
    target: InfoTab,
    label: impl IntoReactive<SharedString> + 'static,
) -> impl IntoElement {
    let active = move || s.info_tab.get() == target;
    button()
        .h(px(26.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(999.0))
        .bg(move || {
            if active() {
                theme().accent
            } else {
                theme().background
            }
        })
        .border_1()
        .border_color(move || {
            if active() {
                theme().primary
            } else {
                theme().border
            }
        })
        .hover(|st| st.opacity(0.9))
        .on_press(move || s.info_tab.set(target))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

fn breadcrumb_segment_button(
    s: Scan,
    seg: BreadcrumbSegment,
    is_root: bool,
    is_current: bool,
) -> impl IntoElement {
    let label = seg.label.clone();
    let a11y = if is_root {
        nsh_core::t!("files_ui.treemap_root")
    } else {
        label.clone()
    };
    let target = seg.focus_path;
    button()
        .h(px(24.0))
        .px(px(6.0))
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(move || {
            if is_current {
                theme().accent
            } else {
                theme().accent.opacity(0.0)
            }
        })
        .hover(move |st| {
            if is_current {
                st
            } else {
                st.bg(move || theme().accent)
            }
        })
        .accessibility_label(a11y)
        .on_press(move || {
            if !is_current {
                s.enter_focus(target.clone());
                s.canvas_ref.focus();
            }
        })
        .child(
            text(label)
                .max_w(px(180.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(if is_current {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(move || {
                    if is_current {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

fn breadcrumb_bar(s: Scan, report: &Report) -> View {
    let more_open = signal(false);
    let more_ref = element_ref();
    let root = report.root.clone();
    let focus_path = s.focus_path.get();
    let segments = breadcrumb_segments(&root, &focus_path);
    let total_len = segments.len();
    let collapsed = collapse_breadcrumbs(&segments);
    let has_hidden = !collapsed.hidden.is_empty();
    let hidden_items = collapsed.hidden;

    let mut bar = row().w_full().min_w(px(0.0)).flex_wrap().gap(px(2.0));

    for (idx, seg) in collapsed.leading.into_iter().enumerate() {
        if idx > 0 {
            bar = bar.child(hint("›"));
        }
        let is_current = !has_hidden && idx + 1 == total_len;
        bar = bar.child(breadcrumb_segment_button(s, seg, idx == 0, is_current));
    }

    if has_hidden {
        let more_label = nsh_core::t!("files_ui.treemap_more");
        bar = bar
            .child(hint("›"))
            .child(
                button()
                    .h(px(24.0))
                    .px(px(6.0))
                    .flex_row()
                    .items_center()
                    .rounded(px(6.0))
                    .hover(|st| st.bg(move || theme().accent))
                    .accessibility_label(more_label)
                    .element_ref(&more_ref)
                    .on_press(move || more_open.set(!more_open.get_untracked()))
                    .child(
                        text("…")
                            .text_size(px(12.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            )
            .child(when(more_open, move || {
                let items = hidden_items.clone();
                overlay()
                    .anchor(&more_ref)
                    .placement(Placement::Bottom)
                    .align(Align::Start)
                    .margin(Points(4.0))
                    .on_press_outside(move |_: &Point<Points>| more_open.set(false))
                    .on_cancel(move || more_open.set(false))
                    .child(
                        card()
                            .min_w(px(160.0))
                            .max_w(px(320.0))
                            .gap(px(2.0))
                            .px(px(6.0))
                            .py(px(6.0))
                            .shadow_md()
                            .children(items.into_iter().map(|seg| {
                                let label = seg.label;
                                let target = seg.focus_path;
                                let full_path = target.clone();
                                button()
                                    .w_full()
                                    .h(px(28.0))
                                    .px(px(8.0))
                                    .flex_row()
                                    .items_center()
                                    .rounded(px(6.0))
                                    .hover(|st| st.bg(move || theme().accent))
                                    .accessibility_label(full_path)
                                    .on_press(move || {
                                        more_open.set(false);
                                        s.enter_focus(target.clone());
                                        s.canvas_ref.focus();
                                    })
                                    .child(
                                        text(label)
                                            .max_w_full()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(move || theme().foreground),
                                    )
                            })),
                    )
            }));

        let trailing_len = collapsed.trailing.len();
        for (idx, seg) in collapsed.trailing.into_iter().enumerate() {
            bar = bar.child(hint("›")).child(breadcrumb_segment_button(
                s,
                seg,
                false,
                idx + 1 == trailing_len,
            ));
        }
    }

    bar
}

fn tile_view(node: &VisibleNode, children: Vec<View>, ctx: &TileCtx) -> View {
    let mut hash: u32 = 2_166_136_261;
    for b in node.name.bytes() {
        hash = (hash ^ b as u32).wrapping_mul(16_777_619);
    }
    let token = TILE_PALETTE[(hash as usize) % TILE_PALETTE.len()];
    let opacity = 0.34 + (hash % 3) as f32 * 0.1;
    let abs_cx = node.rect.x + node.rect.w * 0.5;
    let abs_cy = node.rect.y + node.rect.h * 0.5;
    let path_sel: Rc<str> = Rc::from(node.path.as_str());
    let path_sel_bg = Rc::clone(&path_sel);
    let path_hover = node.path.clone();
    let path_press = node.path.clone();
    let path_mark = node.path.clone();
    let is_dir = node.is_dir;
    let scan = ctx.scan;
    let hover_path = ctx.hover_path;
    let focus_root_path = Rc::clone(&ctx.focus_root_path);

    let is_selected = move || {
        scan.selected_path
            .with(|sel| sel.as_deref() == Some(path_sel.as_ref()))
    };
    let is_selected_bg = move || {
        scan.selected_path
            .with(|sel| sel.as_deref() == Some(path_sel_bg.as_ref()))
    };
    let is_pending = move || scan.pending.with(|m| m.contains_key(&path_mark));

    let surface = view()
        .absolute()
        .left(relative(node.local_rect.x))
        .top(relative(node.local_rect.y))
        .w(relative(node.local_rect.w))
        .h(relative(node.local_rect.h))
        .overflow_hidden()
        .transition_colors()
        .duration(motion_duration())
        .ease_out()
        .style_with(move |st| {
            if is_selected() {
                st.border_2().border_color(theme().primary)
            } else {
                st.border_1().border_color(theme().background.opacity(0.85))
            }
        })
        .bg(move || {
            let alpha = if is_selected_bg() {
                (opacity + 0.22).min(0.85)
            } else {
                opacity
            };
            tile_color(token).opacity(alpha)
        })
        .hover(|st| st.border_color(move || theme().primary))
        .on_mouse_enter(move |_: &MouseEvent| {
            hover_path.set(Some(path_hover.clone()));
            if scan.zoom.get_untracked() <= ZOOM_MIN + 0.001 {
                scan.zoom_center.set((abs_cx, abs_cy));
            }
        })
        .on_press(move || {
            scan.canvas_ref.focus();
            if scan.zoom.get_untracked() <= ZOOM_MIN + 0.001 {
                scan.zoom_center.set((abs_cx, abs_cy));
            }
            let already_selected = scan
                .selected_path
                .with_untracked(|sel| sel.as_deref() == Some(path_press.as_str()));
            if already_selected && is_dir && path_press.as_str() != focus_root_path.as_ref() {
                scan.enter_focus(path_press.clone());
                hover_path.set(None);
            } else {
                scan.selected_path.set(Some(path_press.clone()));
                hover_path.set(Some(path_press.clone()));
            }
        });

    if node.leaf {
        surface
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(2.0))
            .child(when(is_pending, || {
                text(nsh_core::t!("files_ui.check"))
                    .absolute()
                    .top(px(2.0))
                    .right(px(4.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(move || theme().primary)
            }))
            .child(
                text(node.name.clone())
                    .max_w_full()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(move || theme().foreground),
            )
            .child(
                text(ctx.metric.format_value(node.value))
                    .max_w_full()
                    .truncate()
                    .text_size(px(10.0))
                    .text_color(move || theme().muted_foreground),
            )
    } else {
        surface.children(children)
    }
}

/// Rebuilds the parent nesting from the published pre-order layout, so the
/// drawn order and stacking match the navigation order exactly.
fn render_level(
    layout: &[VisibleNode],
    cursor: &mut usize,
    parent_depth: usize,
    ctx: &TileCtx,
) -> Vec<View> {
    let mut views = Vec::new();
    while *cursor < layout.len() && layout[*cursor].depth == parent_depth + 1 {
        let node = &layout[*cursor];
        *cursor += 1;
        let children = if node.leaf {
            Vec::new()
        } else {
            render_level(layout, cursor, node.depth, ctx)
        };
        views.push(tile_view(node, children, ctx));
    }
    views
}

fn treemap_detail_bar(s: Scan, report: Rc<Report>, hover_path: Signal<Option<String>>) -> View {
    let report_for_text = Rc::clone(&report);
    let report_for_enter = Rc::clone(&report);
    row()
        .w_full()
        .min_w(px(0.0))
        .items_center()
        .gap(px(8.0))
        .child(
            view().flex_1().min_w(px(0.0)).overflow_hidden().child(
                text(move || {
                    let metric = s.metric.get();
                    let report_total = metric.report_total(&report_for_text);
                    let focus_path = s.focus_path.get();
                    let focus_node = resolve_focus_node(&report_for_text, &focus_path);
                    let target_node = s
                        .selected_path
                        .get()
                        .and_then(|p| find_node(&report_for_text.tree, &p))
                        .or_else(|| {
                            hover_path
                                .get()
                                .and_then(|p| find_node(&report_for_text.tree, &p))
                        })
                        .unwrap_or(focus_node);
                    node_info(
                        &target_node.path,
                        metric,
                        metric.value(target_node),
                        report_total,
                    )
                })
                .max_w_full()
                .truncate()
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
            ),
        )
        .child(dynamic(move || {
            let focus_path = s.focus_path.get();
            let focus_root = resolve_focus_node(&report_for_enter, &focus_path)
                .path
                .clone();
            let selected = s.selected_path.get()?;
            let node = find_node(&report_for_enter.tree, &selected)?;
            if !node.is_dir || node.path == focus_root {
                return None;
            }
            let target = node.path.clone();
            Some(small_button(
                nsh_core::t!("files_ui.treemap_enter"),
                move || {
                    s.enter_focus(target.clone());
                    hover_path.set(None);
                    s.canvas_ref.focus();
                },
            ))
        }))
}

fn treemap_selected_bar(s: Scan) -> View {
    view().w_full().min_w(px(0.0)).child(dynamic(move || {
        s.pending.with(|map| {
            if map.is_empty() {
                return view()
                    .w_full()
                    .child(hint(nsh_core::t!("files_ui.treemap_selected_empty")));
            }
            let count = map.len();
            let total = map.values().fold(0u64, |acc, sz| acc.saturating_add(*sz));
            let preview: Vec<(String, u64)> = map
                .iter()
                .take(SELECTED_PREVIEW_LIMIT)
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            let remaining = count.saturating_sub(SELECTED_PREVIEW_LIMIT);
            let mut col = view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(hint(nsh_core::t!(
                    "files_ui.cleanup_selected_summary",
                    count = count,
                    size = fmt_bytes(total)
                )));
            for (path, size) in preview {
                col = col.child(
                    row()
                        .w_full()
                        .min_w(px(0.0))
                        .gap(px(8.0))
                        .child(
                            text(path)
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(move || theme().foreground),
                        )
                        .child(hint(fmt_bytes(size))),
                );
            }
            if remaining > 0 {
                col = col.child(hint(nsh_core::t!(
                    "files_ui.treemap_selected_more",
                    count = remaining
                )));
            }
            col
        })
    }))
}

fn treemap(s: Scan, report: Rc<Report>) -> View {
    let hover_path = signal(None::<String>);
    let viewport_size = signal((0.0_f32, 0.0_f32));
    let header_width = signal(0.0_f32);
    let report_for_crumb = Rc::clone(&report);
    let report_for_detail = Rc::clone(&report);

    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .style_with(move |st| {
            if s.canvas_focused.get() {
                st.border_color(theme().primary.opacity(0.65))
            } else {
                st.border_color(theme().border)
            }
        })
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .justify_between()
                .gap(px(8.0))
                .on_layout(move |b: &Bounds<Points>| header_width.set(b.size.width.0))
                .child(heading(nsh_core::t!("files_ui.treemap")))
                .child(
                    row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(hint(nsh_core::t!("files_ui.treemap_depth")))
                        .child(
                            slider()
                                .min(1.0)
                                .max(3.0)
                                .step(1.0)
                                .value(move || SliderValue::Single(s.depth.get() as f64))
                                .accessibility_label(nsh_core::t!("files_ui.treemap_depth"))
                                .on_change(move |v: &SliderValue| {
                                    s.depth.set(v.start().clamp(1.0, 3.0) as u8);
                                })
                                .track_style(|st| {
                                    st.w(px(96.0)).min_w(px(72.0)).h(px(20.0)).justify_center()
                                })
                                .indicator_style(|st| st.h(px(4.0)).rounded_full())
                                .thumb_style(|st| st.size(px(14.0)).rounded_full()),
                        )
                        .child(hint(move || {
                            nsh_core::t!("files_ui.treemap_depth_value", depth = s.depth.get())
                        }))
                        .child(
                            button_secondary_state(
                                "−",
                                move || s.zoom.get() <= ZOOM_MIN + 0.001,
                                move || s.step_zoom(-ZOOM_STEP),
                            )
                            .h(px(26.0))
                            .px(px(8.0))
                            .accessibility_label(nsh_core::t!("files_ui.treemap_zoom_out")),
                        )
                        .child(hint(move || {
                            format!("{}%", (s.zoom.get() * 100.0).round() as u32)
                        }))
                        .child(
                            button_secondary_state(
                                "＋",
                                move || s.zoom.get() >= ZOOM_MAX - 0.001,
                                move || s.step_zoom(ZOOM_STEP),
                            )
                            .h(px(26.0))
                            .px(px(8.0))
                            .accessibility_label(nsh_core::t!("files_ui.treemap_zoom_in")),
                        )
                        .child(
                            button_secondary_state(
                                nsh_core::t!("files_ui.treemap_zoom_reset"),
                                move || s.zoom.get() <= ZOOM_MIN + 0.001,
                                move || s.reset_zoom(),
                            )
                            .h(px(26.0))
                            .px(px(8.0)),
                        ),
                ),
        )
        .child(dynamic(move || breadcrumb_bar(s, &report_for_crumb)))
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap(px(8.0))
                .child(
                    row()
                        .items_center()
                        .gap(px(6.0))
                        .child(info_tab_chip(
                            s,
                            InfoTab::Detail,
                            nsh_core::t!("files_ui.treemap_tab_detail"),
                        ))
                        .child(info_tab_chip(s, InfoTab::Selected, move || {
                            nsh_core::t!(
                                "files_ui.treemap_tab_selected",
                                count = s.pending.with(BTreeMap::len)
                            )
                        })),
                )
                .child(when(
                    move || show_treemap_hint(header_width.get()),
                    move || hint(nsh_core::t!("files_ui.treemap_hint")),
                )),
        )
        .child(dynamic(move || match s.info_tab.get() {
            InfoTab::Detail => treemap_detail_bar(s, Rc::clone(&report_for_detail), hover_path),
            InfoTab::Selected => treemap_selected_bar(s),
        }))
        .child(
            view()
                .w_full()
                .h(px(320.0))
                .relative()
                .overflow_hidden()
                .rounded(move || theme().radius)
                .bg(move || theme().background)
                .focusable(true)
                .element_ref(&s.canvas_ref)
                .label(nsh_core::t!("files_ui.treemap"))
                .focus_visible(|st| st.border_2().border_color(move || theme().primary))
                .on_focus(move |_: &()| s.canvas_focused.set(true))
                .on_blur(move |_: &()| s.canvas_focused.set(false))
                .on_layout(move |b: &Bounds<Points>| {
                    viewport_size.set((b.size.width.0, b.size.height.0));
                })
                .on_press(move || s.canvas_ref.focus())
                .on_pinch(move |e: &PinchEvent| {
                    let (vw, vh) = viewport_size.get_untracked();
                    if vw > 1.0 && vh > 1.0 {
                        let nx = (e.position.x.0 / vw).clamp(0.0, 1.0);
                        let ny = (e.position.y.0 / vh).clamp(0.0, 1.0);
                        s.zoom_center.set((nx, ny));
                    }
                    let next = s.zoom.get_untracked() * (1.0 + e.delta.0);
                    s.set_zoom(next);
                })
                .on_key_down(move |e: &KeyEvent| {
                    let layout = s.layout.get();
                    canvas_key(
                        s,
                        &layout,
                        e.key.as_str(),
                        e.modifiers.cmd || e.modifiers.ctrl,
                    );
                })
                .child(
                    view()
                        .absolute()
                        .left(move || {
                            relative(zoomed_canvas_rect(s.zoom.get(), s.zoom_center.get()).x)
                        })
                        .top(move || {
                            relative(zoomed_canvas_rect(s.zoom.get(), s.zoom_center.get()).y)
                        })
                        .w(move || {
                            relative(zoomed_canvas_rect(s.zoom.get(), s.zoom_center.get()).w)
                        })
                        .h(move || {
                            relative(zoomed_canvas_rect(s.zoom.get(), s.zoom_center.get()).h)
                        })
                        .transition_all()
                        .duration(motion_duration())
                        .ease_out()
                        .child(dynamic(move || {
                            let layout = s.layout.get();
                            let Some(root) = layout.first() else {
                                return view();
                            };
                            let ctx = TileCtx {
                                scan: s,
                                hover_path,
                                focus_root_path: Rc::from(root.path.as_str()),
                                metric: s.metric.get(),
                            };
                            let mut cursor = 1;
                            let children = if root.leaf {
                                Vec::new()
                            } else {
                                render_level(&layout, &mut cursor, root.depth, &ctx)
                            };
                            tile_view(root, children, &ctx)
                        })),
                ),
        )
}

fn move_selection(s: Scan, nodes: &[VisibleNode], delta: isize) {
    let next = s
        .selected_path
        .with_untracked(|cur| step_selection(nodes, cur.as_deref(), delta));
    if let Some(next_path) = next {
        if let Some(node) = nodes.iter().find(|n| n.path == next_path)
            && s.zoom.get_untracked() <= ZOOM_MIN + 0.001
        {
            s.zoom_center.set((
                node.rect.x + node.rect.w * 0.5,
                node.rect.y + node.rect.h * 0.5,
            ));
        }
        s.selected_path.set(Some(next_path));
    }
}

fn enter_selection(s: Scan, nodes: &[VisibleNode], root_path: &str) {
    let target = s.selected_path.with_untracked(|cur| {
        cur.as_deref()
            .and_then(|p| nodes.iter().find(|n| n.path == p))
            .filter(|n| n.is_dir && n.path != root_path)
            .map(|n| n.path.clone())
    });
    if let Some(path) = target {
        s.enter_focus(path);
        s.canvas_ref.focus();
    }
}

fn toggle_selection(s: Scan, nodes: &[VisibleNode]) {
    let target = s.selected_path.with_untracked(|cur| {
        cur.as_deref()
            .and_then(|p| nodes.iter().find(|n| n.path == p))
            .filter(|n| n.path != "/")
            .map(|n| (n.path.clone(), n.size))
    });
    if let Some((path, size)) = target {
        s.pending.update(|map| match map.entry(path) {
            std::collections::btree_map::Entry::Occupied(entry) => {
                entry.remove();
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(size);
            }
        });
    }
}

/// Graph keys are handled by the canvas's own `on_key_down`, so they only
/// apply while the graph has focus; the slider and other controls keep theirs.
fn canvas_key(s: Scan, layout: &[VisibleNode], key: &str, shortcut: bool) -> bool {
    if !s.canvas_focused.get_untracked() {
        return false;
    }
    let nodes = navigable(layout);
    let root_path = layout.first().map(|n| n.path.as_str()).unwrap_or("/");
    match (key, shortcut) {
        ("ArrowLeft" | "ArrowUp", false) => move_selection(s, nodes, -1),
        ("ArrowRight" | "ArrowDown", false) => move_selection(s, nodes, 1),
        ("Enter", false) => enter_selection(s, nodes, root_path),
        (" ", false) => toggle_selection(s, nodes),
        ("Escape", false) => s.canvas_ref.blur(),
        ("+" | "=", true) => s.step_zoom(ZOOM_STEP),
        ("-", true) => s.step_zoom(-ZOOM_STEP),
        ("0", true) => s.reset_zoom(),
        _ => return false,
    }
    true
}

fn unreadable_paths_card(paths: &[String]) -> View {
    card()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(heading(nsh_core::t!(
            "files_ui.unreadable_title",
            count = paths.len()
        )))
        .child(hint(nsh_core::t!("files_ui.unreadable_hint")))
        .child(
            scroll().w_full().min_w(px(0.0)).h(px(160.0)).child(
                view()
                    .flex_col()
                    .w_full()
                    .min_w(px(0.0))
                    .children(paths.iter().map(|path| {
                        let label = path.clone();
                        let value = path.clone();
                        view()
                            .w_full()
                            .min_w(px(0.0))
                            .py(px(5.0))
                            .border_b_1()
                            .border_color(move || theme().border)
                            .label(label)
                            .child(
                                text(value)
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(move || theme().foreground),
                            )
                    })),
            ),
        )
}

fn ranking(s: Scan, title: String, items: &[Rank]) -> View {
    let pending = s.pending;
    let mut table = card()
        .flex_1()
        .min_w(px(240.0))
        .max_w_full()
        .overflow_hidden()
        .child(heading(title));
    if items.is_empty() {
        return table.child(hint(nsh_core::t!("files_ui.empty")));
    }
    let top = items.iter().take(50).cloned().collect::<Vec<_>>();
    table = table.child(scroll().w_full().min_w(px(0.0)).h(px(330.0)).child(
        view().flex_col().child(each(
            move || top.clone(),
            |item: &Rank| item.path.clone(),
            move |item, _| {
                let checked =
                    move || item.with(|entry| pending.with(|m| m.contains_key(&entry.path)));
                nsh_base::checkbox()
                    .checked(checked)
                    .disabled(move || item.with(|entry| entry.path == "/"))
                    .on_change(move |enabled: &bool| {
                        let entry = item.get_untracked();
                        pending.update(|map| {
                            if *enabled {
                                map.insert(entry.path, entry.size);
                            } else {
                                map.remove(&entry.path);
                            }
                        });
                    })
                    .w_full()
                    .flex_row()
                    .items_center()
                    .py(px(7.0))
                    .gap(px(8.0))
                    .border_b_1()
                    .border_color(move || theme().border)
                    .hover(|style| style.bg(move || theme().accent))
                    .child(
                        view()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(move || theme().input)
                            .items_center()
                            .justify_center()
                            .bg(move || {
                                if checked() {
                                    theme().primary
                                } else {
                                    theme().background
                                }
                            })
                            .child(when(checked, || {
                                text(nsh_core::t!("files_ui.check"))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().primary_foreground)
                            })),
                    )
                    .child(
                        text(move || item.get().path)
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(move || theme().foreground),
                    )
                    .child(hint(move || item.with(|entry| fmt_bytes(entry.size))))
            },
        )),
    ));
    table
}

fn tab_bar(s: Scan, cleanup_count: usize) -> impl IntoElement {
    let cleanup_label = if cleanup_count > 0 {
        nsh_core::t!("files_ui.tab_cleanup_count", count = cleanup_count)
    } else {
        nsh_core::t!("files_ui.tab_cleanup")
    };
    let overview_label = nsh_core::t!("files_ui.tab_overview");
    let tab_view = |target: ScanTab, label: String| {
        tab()
            .selected(move || s.tab.get() == target)
            .accessibility_label(label.clone())
            .on_press(move |_: &()| s.tab.set(target))
            .child(
                text(label)
                    .h(px(30.0))
                    .px(px(12.0))
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .rounded(px(999.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if s.tab.get() == target {
                            theme().primary_foreground
                        } else {
                            theme().foreground
                        }
                    }),
            )
    };
    tabs()
        .orientation(Axis::Horizontal)
        .accessibility_label(nsh_core::t!("files_ui.scan_views_label"))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .indicator_style(|st| {
            st.top(px(0.0))
                .bottom(px(0.0))
                .rounded_full()
                .bg(move || theme().primary)
        })
        .child(tab_view(ScanTab::Overview, overview_label))
        .child(tab_view(ScanTab::Cleanup, cleanup_label))
}

fn overview_view(state: Files, report: Rc<Report>) -> View {
    let s = state.scan;
    let busy = state.busy;
    let mut root_view = view()
        .flex_col()
        .gap(px(12.0))
        .child(metric_bar(s))
        .child(statistics(&report))
        .child(treemap(s, Rc::clone(&report)))
        .child(
            row()
                .w_full()
                .min_w(px(0.0))
                .flex_wrap()
                .items_start()
                .child(ranking(
                    s,
                    nsh_core::t!("files_ui.largest_files"),
                    &report.largest_files,
                ))
                .child(ranking(
                    s,
                    nsh_core::t!("files_ui.largest_dirs"),
                    &report.largest_dirs,
                )),
        );
    if !report.error_paths.is_empty() {
        root_view = root_view.child(unreadable_paths_card(&report.error_paths));
    }
    root_view.child(
        row()
            .flex_wrap()
            .justify_end()
            .child(hint(move || {
                nsh_core::t!("files_ui.pending", count = s.pending.with(BTreeMap::len))
            }))
            .child(button_secondary_state(
                nsh_core::t!("files_ui.clear"),
                move || s.pending.with(BTreeMap::is_empty),
                move || s.pending.set(BTreeMap::new()),
            ))
            .child(button_danger_outline(
                nsh_core::t!("files_ui.review"),
                move || busy.get() || s.pending.with(BTreeMap::is_empty),
                move || cleanup::review(state.clone()),
            )),
    )
}

fn results(state: Files, report: Rc<Report>) -> View {
    let s = state.scan;
    let cleanup_count: usize = report.cleanup_groups.iter().map(|g| g.item_count).sum();
    view()
        .flex_col()
        .gap(px(12.0))
        .child(tab_bar(s, cleanup_count))
        .child(dynamic(move || match s.tab.get() {
            ScanTab::Overview => overview_view(state.clone(), Rc::clone(&report)),
            ScanTab::Cleanup => cleanup::view(state.clone(), Rc::clone(&report)),
        }))
}

pub(super) fn panel(state: Files) -> View {
    let s = state.scan;
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .child(controls(s))
                    .child(cleanup::quarantine_panel(state.clone()))
                    .child(dynamic(move || {
                        (s.phase.get() == Phase::Done)
                            .then(|| s.report.get().map(|r| results(state.clone(), r)))
                            .flatten()
                    })),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node(size: u64, apparent: u64, files: u64) -> Node {
        Node {
            name: "n".into(),
            path: "/n".into(),
            size,
            apparent,
            files,
            is_dir: false,
            children: Vec::new(),
        }
    }

    fn dir_node(name: &str, path: &str, size: u64, children: Vec<Node>) -> Node {
        Node {
            name: name.into(),
            path: path.into(),
            size,
            apparent: size,
            files: 1,
            is_dir: true,
            children,
        }
    }

    fn file_node(name: &str, path: &str, size: u64) -> Node {
        Node {
            name: name.into(),
            path: path.into(),
            size,
            apparent: size,
            files: 1,
            is_dir: false,
            children: Vec::new(),
        }
    }

    fn sample_report(tree: Node) -> Report {
        Report {
            scan_id: "s1".into(),
            root: tree.path.clone(),
            state: Phase::Done,
            total_allocated: tree.size,
            total_apparent: tree.apparent,
            files: tree.files,
            dirs: 1,
            symlinks: 0,
            hardlinks_deduped: 0,
            errors: 0,
            elapsed_ms: 1,
            tree,
            largest_files: Vec::new(),
            largest_dirs: Vec::new(),
            cleanup_groups: Vec::new(),
            error_paths: Vec::new(),
        }
    }

    #[test]
    fn node_deserializes_files_with_default() {
        let missing: Node = serde_json::from_value(json!({
            "name": "a",
            "path": "/a",
            "size": 100,
            "apparent": 80,
            "is_dir": false,
            "children": []
        }))
        .expect("deserialize node without files");
        assert_eq!(missing.files, 0);

        let present: Node = serde_json::from_value(json!({
            "name": "b",
            "path": "/b",
            "size": 200,
            "apparent": 150,
            "files": 5,
            "is_dir": true,
            "children": []
        }))
        .expect("deserialize node with files");
        assert_eq!(present.files, 5);
    }

    #[test]
    fn metric_weight_clamps_zero_files_to_one() {
        let empty = sample_node(0, 0, 0);
        assert_eq!(Metric::Disk.weight(&empty), 0);
        assert_eq!(Metric::Apparent.weight(&empty), 0);
        assert_eq!(Metric::Files.weight(&empty), 1);

        let populated = sample_node(4096, 1024, 7);
        assert_eq!(Metric::Disk.weight(&populated), 4096);
        assert_eq!(Metric::Apparent.weight(&populated), 1024);
        assert_eq!(Metric::Files.weight(&populated), 7);
    }

    #[test]
    fn node_info_formats_metrics_and_percentages() {
        crate::with_page_owner(|| {
            let disk = node_info("/a", Metric::Disk, 512, 1024);
            assert!(disk.contains("/a"), "unexpected disk info: {disk}");
            assert!(
                disk.contains(&fmt_bytes(512)),
                "unexpected disk bytes: {disk}"
            );
            assert!(disk.contains("50.0%"), "unexpected disk pct: {disk}");

            let apparent = node_info("/b", Metric::Apparent, 256, 1024);
            assert!(
                apparent.contains(&fmt_bytes(256)),
                "unexpected apparent bytes: {apparent}"
            );
            assert!(
                apparent.contains("25.0%"),
                "unexpected apparent pct: {apparent}"
            );

            let files = node_info("/c", Metric::Files, 3, 12);
            assert!(
                files.contains(&nsh_core::t!("files_ui.node_files", count = 3)),
                "unexpected files label: {files}"
            );
            assert!(files.contains("25.0%"), "unexpected files pct: {files}");

            let zero_total = node_info("/z", Metric::Files, 0, 0);
            assert!(
                zero_total.contains("0.0%"),
                "unexpected zero-total pct: {zero_total}"
            );
        });
    }

    #[test]
    fn report_deserializes_with_and_without_cleanup_groups() {
        let base = json!({
            "scan_id": "s1",
            "root": "/tmp",
            "state": "done",
            "total_allocated": 100,
            "total_apparent": 80,
            "files": 1,
            "dirs": 1,
            "symlinks": 0,
            "hardlinks_deduped": 0,
            "errors": 0,
            "elapsed_ms": 5,
            "tree": {
                "name": "tmp",
                "path": "/tmp",
                "size": 100,
                "apparent": 80,
                "files": 1,
                "is_dir": true,
                "children": []
            },
            "largest_files": [],
            "largest_dirs": []
        });
        let without: Report = serde_json::from_value(base.clone()).expect("without cleanup_groups");
        assert!(without.cleanup_groups.is_empty());

        let mut with_groups = base;
        with_groups["cleanup_groups"] = json!([{
            "id": "cache",
            "total_allocated": 4096,
            "total_apparent": 2048,
            "item_count": 1,
            "items": [{
                "path": "/tmp/.cache",
                "name": ".cache",
                "allocated": 4096,
                "apparent": 2048,
                "files": 2,
                "is_dir": true,
                "reason": "应用或工具缓存目录"
            }]
        }]);
        let parsed: Report = serde_json::from_value(with_groups).expect("with cleanup_groups");
        assert_eq!(parsed.cleanup_groups.len(), 1);
        assert_eq!(parsed.cleanup_groups[0].id, "cache");
        assert_eq!(parsed.cleanup_groups[0].items.len(), 1);
    }

    #[test]
    fn report_deserializes_error_paths_with_default() {
        let base = json!({
            "scan_id": "s2",
            "root": "/",
            "state": "done",
            "total_allocated": 10,
            "total_apparent": 10,
            "files": 1,
            "dirs": 1,
            "symlinks": 0,
            "hardlinks_deduped": 0,
            "errors": 2,
            "elapsed_ms": 3,
            "tree": {
                "name": "/",
                "path": "/",
                "size": 10,
                "apparent": 10,
                "files": 1,
                "is_dir": true,
                "children": []
            },
            "largest_files": [],
            "largest_dirs": []
        });
        let without: Report = serde_json::from_value(base.clone()).expect("without error_paths");
        assert!(without.error_paths.is_empty());

        let mut with_paths = base;
        with_paths["error_paths"] = json!(["/root/secret", "/proc/1/mem"]);
        let parsed: Report = serde_json::from_value(with_paths).expect("with error_paths");
        assert_eq!(parsed.error_paths, vec!["/root/secret", "/proc/1/mem"]);
    }

    #[test]
    fn visible_nodes_respects_depth_limit_and_layout_order() {
        let tree = dir_node(
            "root",
            "/",
            100,
            vec![
                file_node("small.bin", "/small.bin", 20),
                dir_node(
                    "big",
                    "/big",
                    80,
                    vec![dir_node(
                        "mid",
                        "/big/mid",
                        60,
                        vec![file_node("deep.log", "/big/mid/deep.log", 60)],
                    )],
                ),
            ],
        );

        let nav = |depth: u8, budget: usize| {
            navigable(&visible_layout(&tree, Metric::Disk, depth, budget)).to_vec()
        };

        let d1 = nav(1, TREEMAP_NODE_BUDGET);
        let d1_paths: Vec<&str> = d1.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(d1_paths, vec!["/big", "/small.bin"]);

        let d2 = nav(2, TREEMAP_NODE_BUDGET);
        let d2_paths: Vec<&str> = d2.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(d2_paths, vec!["/big", "/big/mid", "/small.bin"]);

        let d3 = nav(3, TREEMAP_NODE_BUDGET);
        let d3_paths: Vec<&str> = d3.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(
            d3_paths,
            vec!["/big", "/big/mid", "/big/mid/deep.log", "/small.bin"]
        );

        let limited = nav(3, 2);
        let limited_paths: Vec<&str> = limited.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(limited_paths, vec!["/big"]);
    }

    #[test]
    fn breadcrumb_segments_and_collapsing_above_four() {
        let root_only = breadcrumb_segments("/", "");
        assert_eq!(root_only.len(), 1);
        assert_eq!(root_only[0].label, "/");
        assert_eq!(root_only[0].focus_path, "");

        let four = breadcrumb_segments("/var/log", "/var/log/a/b/c");
        assert_eq!(
            four.iter()
                .map(|s| (s.label.as_str(), s.focus_path.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("log", ""),
                ("a", "/var/log/a"),
                ("b", "/var/log/a/b"),
                ("c", "/var/log/a/b/c"),
            ]
        );
        let c4 = collapse_breadcrumbs(&four);
        assert_eq!(c4.leading.len(), 4);
        assert!(c4.hidden.is_empty());
        assert!(c4.trailing.is_empty());

        let six = breadcrumb_segments("/var", "/var/a/b/c/d/e");
        let c6 = collapse_breadcrumbs(&six);
        assert_eq!(c6.leading.len(), 1);
        assert_eq!(c6.leading[0].label, "var");
        assert_eq!(
            c6.hidden
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            c6.trailing
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["d", "e"]
        );

        let outside = breadcrumb_segments("/var", "/var2/sub");
        assert_eq!(outside.len(), 1);
        assert_eq!(outside[0].label, "var");
    }

    #[test]
    fn zoomed_canvas_rect_clamps_bounds_and_preserves_center() {
        let identity = zoomed_canvas_rect(1.0, (0.2, 0.8));
        assert_eq!(
            identity,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0
            }
        );

        let mid = zoomed_canvas_rect(2.0, (0.5, 0.5));
        assert!((mid.x - (-0.5)).abs() < 1e-5);
        assert!((mid.y - (-0.5)).abs() < 1e-5);
        assert!((mid.w - 2.0).abs() < 1e-5);
        assert!((mid.h - 2.0).abs() < 1e-5);

        let focus = (0.35, 0.65);
        let zoomed = zoomed_canvas_rect(2.5, focus);
        assert!((zoomed.x + focus.0 * zoomed.w - focus.0).abs() < 1e-5);
        assert!((zoomed.y + focus.1 * zoomed.h - focus.1).abs() < 1e-5);

        let corner = zoomed_canvas_rect(5.0, (0.0, 1.0));
        assert!((corner.w - ZOOM_MAX).abs() < 1e-5);
        assert!((corner.x - 0.0).abs() < 1e-5);
        assert!((corner.y - (1.0 - ZOOM_MAX)).abs() < 1e-5);

        let below_min = zoomed_canvas_rect(0.2, (0.4, 0.4));
        assert!((below_min.w - ZOOM_MIN).abs() < 1e-5);
        assert_eq!(below_min.x, 0.0);
        assert_eq!(below_min.y, 0.0);
    }

    #[test]
    fn step_selection_and_resolve_focus_fallback() {
        let tree = dir_node(
            "root",
            "/",
            100,
            vec![dir_node("a", "/a", 60, vec![]), file_node("b", "/b", 40)],
        );
        let report = sample_report(tree);
        assert_eq!(resolve_focus_node(&report, "").path, "/");
        assert_eq!(resolve_focus_node(&report, "/a").path, "/a");
        assert_eq!(resolve_focus_node(&report, "/b").path, "/");
        assert_eq!(resolve_focus_node(&report, "/missing").path, "/");

        let layout = visible_layout(&report.tree, Metric::Disk, 3, TREEMAP_NODE_BUDGET);
        let nodes = navigable(&layout);
        assert_eq!(step_selection(nodes, None, 1).as_deref(), Some("/a"));
        assert_eq!(step_selection(nodes, None, -1).as_deref(), Some("/b"));
        assert_eq!(step_selection(nodes, Some("/a"), 1).as_deref(), Some("/b"));
        assert_eq!(step_selection(nodes, Some("/b"), 1).as_deref(), Some("/a"));
        assert_eq!(step_selection(nodes, Some("/a"), -1).as_deref(), Some("/b"));
        assert_eq!(step_selection(&[], None, 1), None);
    }

    #[test]
    fn scan_invalidate_resets_treemap_state_but_keeps_root() {
        crate::with_page_owner(|| {
            let s = Scan::new(Owner::current());
            s.root.set("/data".into());
            s.focus_path.set("/data/logs".into());
            s.selected_path.set(Some("/data/logs/app.log".into()));
            s.depth.set(1);
            s.zoom.set(2.25);
            s.zoom_center.set((0.2, 0.8));
            s.info_tab.set(InfoTab::Selected);
            s.canvas_focused.set(true);

            s.invalidate();

            assert_eq!(s.root.get_untracked(), "/data");
            assert_eq!(s.focus_path.get_untracked(), "");
            assert_eq!(s.selected_path.get_untracked(), None);
            assert_eq!(s.depth.get_untracked(), 3);
            assert_eq!(s.zoom.get_untracked(), ZOOM_MIN);
            assert_eq!(s.zoom_center.get_untracked(), (0.5, 0.5));
            assert_eq!(s.info_tab.get_untracked(), InfoTab::Detail);
            assert!(!s.canvas_focused.get_untracked());
        });
    }

    #[test]
    fn canvas_focus_events_gate_keys_and_preserve_layout_order() {
        crate::with_page_owner(|| {
            let tree = dir_node(
                "root",
                "/",
                100,
                vec![
                    dir_node("a", "/a", 60, vec![file_node("a1", "/a/a1", 60)]),
                    file_node("b", "/b", 40),
                ],
            );
            let s = Scan::new(Owner::current());
            s.report.set(Some(Rc::new(sample_report(tree))));
            let layout = s.layout.get();
            let expected: Vec<&str> = navigable(&layout).iter().map(|n| n.path.as_str()).collect();
            assert_eq!(expected, vec!["/a", "/a/a1", "/b"]);

            // Unfocused graph leaves arrows and Space to the focused control.
            assert!(!canvas_key(s, &layout, "ArrowRight", false));
            assert!(!canvas_key(s, &layout, " ", false));
            assert_eq!(s.selected_path.get_untracked(), None);
            assert!(s.pending.with(BTreeMap::is_empty));

            s.canvas_focused.set(true);
            let mut visited = Vec::new();
            for _ in 0..expected.len() {
                assert!(canvas_key(s, &layout, "ArrowRight", false));
                visited.push(s.selected_path.get_untracked().unwrap_or_default());
            }
            assert_eq!(visited, expected);
            // Navigation wraps from the last visible node back to the first.
            assert!(canvas_key(s, &layout, "ArrowRight", false));
            assert_eq!(s.selected_path.get_untracked().as_deref(), Some("/a"));

            // Space toggles a cleanup item without duplicates; root is never selectable.
            assert!(canvas_key(s, &layout, " ", false));
            assert_eq!(s.pending.with(|m| m.get("/a").copied()), Some(60));
            assert!(canvas_key(s, &layout, " ", false));
            assert!(s.pending.with(BTreeMap::is_empty));
            s.selected_path.set(Some("/".into()));
            assert!(canvas_key(s, &layout, " ", false));
            assert!(s.pending.with(BTreeMap::is_empty));

            // Enter drills into the selected directory and resets the graph state.
            s.selected_path.set(Some("/a".into()));
            assert!(canvas_key(s, &layout, "Enter", false));
            assert_eq!(s.focus_path.get_untracked(), "/a");
            assert_eq!(s.selected_path.get_untracked(), None);
            assert_eq!(s.zoom.get_untracked(), ZOOM_MIN);

            // Zoom shortcuts work only with a shortcut modifier, never as plain keys.
            let drilled = s.layout.get();
            assert!(!canvas_key(s, &drilled, "+", false));
            assert_eq!(s.zoom.get_untracked(), ZOOM_MIN);
            assert!(canvas_key(s, &drilled, "+", true));
            assert!((s.zoom.get_untracked() - 1.25).abs() < 1e-5);
            assert!(canvas_key(s, &drilled, "0", true));
            assert_eq!(s.zoom.get_untracked(), ZOOM_MIN);
            assert!(canvas_key(s, &drilled, "Escape", false));

            // After leaving the graph, its keys are ignored again.
            s.canvas_focused.set(false);
            assert!(!canvas_key(s, &drilled, "ArrowDown", false));
            assert_eq!(s.selected_path.get_untracked(), None);
        });
    }

    #[test]
    fn layout_memo_is_shared_by_drawing_navigation_and_zoom() {
        crate::with_page_owner(|| {
            let dir_children = |prefix: &str, size: u64| {
                (0..200)
                    .map(|i| {
                        file_node(
                            &format!("f{i}"),
                            &format!("/{prefix}/f{i}"),
                            1 + size / 200 + (i % 3) as u64,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let tree = dir_node(
                "root",
                "/",
                1000,
                vec![
                    dir_node("a", "/a", 600, dir_children("a", 600)),
                    dir_node("b", "/b", 300, dir_children("b", 300)),
                    dir_node("c", "/c", 100, dir_children("c", 100)),
                ],
            );
            let s = Scan::new(Owner::current());
            s.report.set(Some(Rc::new(sample_report(tree))));
            s.canvas_focused.set(true);

            let first = s.layout.get();
            assert_eq!(first.len(), TREEMAP_NODE_BUDGET);
            assert_eq!(first[0].path, "/");
            assert_eq!(first[0].depth, 0);
            assert_eq!(first[1].path, "/a");
            assert_eq!(first[1].depth, 1);

            for _ in 0..4 {
                canvas_key(s, &first, "ArrowRight", false);
                s.step_zoom(ZOOM_STEP);
            }
            let again = s.layout.get();
            assert!(
                Rc::ptr_eq(&first, &again),
                "navigation or zoom re-aggregated the visible tree"
            );

            s.depth.set(1);
            let shallower = s.layout.get();
            assert!(!Rc::ptr_eq(&first, &shallower));
            assert_eq!(
                shallower
                    .iter()
                    .map(|n| n.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["/", "/a", "/b", "/c"]
            );
            assert!(shallower.iter().all(|n| n.depth <= 1));
        });
    }

    #[test]
    fn treemap_controls_adapt_to_narrow_widths() {
        crate::hub_ui::test_locale::run(|| {
            assert!(show_treemap_hint(900.0));
            assert!(!show_treemap_hint(320.0));
            let d1 = nsh_core::t!("files_ui.treemap_depth_value", depth = 1);
            let d2 = nsh_core::t!("files_ui.treemap_depth_value", depth = 2);
            assert_ne!(d1, d2);
            assert!(d2.contains("2"));
            let value = SliderValue::Single(2.0);
            assert_eq!(value.start().clamp(1.0, 3.0) as u8, 2);
            let clamped = SliderValue::Single(9.0).start().clamp(1.0, 3.0) as u8;
            assert_eq!(clamped, 3);
        });
    }

    #[test]
    fn scan_phases_cover_start_counts_and_terminal_states() {
        crate::with_page_owner(|| {
            let s = Scan::new(Owner::current());
            assert!(!s.active());
            s.phase.set(Phase::Starting);
            assert!(s.active());
            assert!(s.progress.with(Option::is_none));

            s.phase.set(Phase::Running);
            s.progress.set(Some(Status {
                scan_id: "s1".into(),
                state: Phase::Running,
                scanned_files: 12,
                scanned_dirs: 3,
                scanned_bytes: 4096,
                elapsed_ms: 600,
                error: None,
            }));
            assert!(s.active());
            assert_eq!(s.progress.with(|p| p.as_ref().unwrap().scanned_files), 12);

            for terminal in [Phase::Cancelled, Phase::Failed, Phase::Done] {
                s.phase.set(terminal);
                assert!(!s.active(), "phase {terminal:?} must end activity");
            }
            assert_eq!(s.progress.with(|p| p.as_ref().unwrap().scanned_files), 12);
        });
    }

    #[test]
    fn scan_invalidate_discards_stale_polls() {
        crate::with_page_owner(|| {
            let s = Scan::new(Owner::current());
            s.phase.set(Phase::Running);
            s.id.set("scan-old".into());
            assert!(s.active_scan("scan-old"));
            assert!(!s.active_scan("scan-other"));

            s.invalidate();
            assert!(!s.active_scan("scan-old"));
            assert_eq!(s.id.get_untracked(), "");

            s.phase.set(Phase::Running);
            s.id.set("scan-new".into());
            assert!(s.active_scan("scan-new"));
            assert!(!s.active_scan("scan-old"));
        });
    }
}
