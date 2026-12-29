use std::collections::HashSet;
use std::sync::Arc;

use serde::Serialize;

pub(super) const DEFAULT_MEDIA_THRESHOLD: u64 = 10 * 1024 * 1024;
pub(super) const CLEANUP_ITEMS_PER_GROUP_LIMIT: usize = 50;

const PROTECTED_SYSTEM_DIRS: &[&str] = &[
    "/", "/bin", "/sbin", "/usr", "/etc", "/lib", "/lib64", "/boot", "/dev", "/proc", "/sys",
    "/run", "/home", "/root",
];

/// 清理建议分组。
///
/// 汇总口径：`item_count`、`total_allocated`、`total_apparent` 按祖先去重后的
/// **组内全部命中项**计算，`items` 最多保留前 `CLEANUP_ITEMS_PER_GROUP_LIMIT` 项（默认 50）。
#[derive(Debug, Clone, Serialize, Eq, PartialEq)]
pub struct CleanupGroup {
    pub id: &'static str,
    pub total_allocated: u64,
    pub total_apparent: u64,
    pub item_count: usize,
    pub items: Vec<CleanupItem>,
}

/// 单条清理建议项。
#[derive(Debug, Clone, Serialize, Eq, PartialEq)]
pub struct CleanupItem {
    #[serde(serialize_with = "super::serialize_arc_str")]
    pub path: Arc<str>,
    pub name: String,
    pub allocated: u64,
    pub apparent: u64,
    pub files: u64,
    pub is_dir: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum GroupKind {
    Cache,
    Build,
    Toolchain,
    Code,
    Media,
}

impl GroupKind {
    pub(super) const ALL: [GroupKind; 5] = [
        GroupKind::Cache,
        GroupKind::Build,
        GroupKind::Toolchain,
        GroupKind::Code,
        GroupKind::Media,
    ];

    pub(super) const fn id(self) -> &'static str {
        match self {
            GroupKind::Cache => "cache",
            GroupKind::Build => "build",
            GroupKind::Toolchain => "toolchain",
            GroupKind::Code => "code",
            GroupKind::Media => "media",
        }
    }

    const fn index(self) -> usize {
        match self {
            GroupKind::Cache => 0,
            GroupKind::Build => 1,
            GroupKind::Toolchain => 2,
            GroupKind::Code => 3,
            GroupKind::Media => 4,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(super) struct CleanupCandidate {
    pub(super) group: GroupKind,
    pub(super) item: CleanupItem,
}

fn normalize_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

pub(super) fn is_protected_path(path: &str, scan_root: &str) -> bool {
    let norm_path = normalize_path(path);
    let norm_root = normalize_path(scan_root);
    norm_path == norm_root || PROTECTED_SYSTEM_DIRS.contains(&norm_path)
}

fn path_ends_with_rel_segments(norm_path: &str, rel_suffix: &str) -> bool {
    match norm_path.strip_suffix(rel_suffix) {
        Some(prefix) => prefix.is_empty() || prefix.ends_with('/'),
        None => false,
    }
}

/// 确定性目录清理规则匹配。
///
/// 优先匹配多段路径规则（避免如 `.nvm/.cache` 被通用 `.cache` 误归入 `cache`），
/// 再匹配单目录名规则。
pub(super) fn match_dir_rule(
    path: &str,
    name: &str,
    scan_root: &str,
) -> Option<(GroupKind, &'static str)> {
    if is_protected_path(path, scan_root) {
        return None;
    }

    let norm_path = normalize_path(path);

    // 多段路径规则：Code / Git
    if path_ends_with_rel_segments(norm_path, ".git/objects/pack") {
        return Some((GroupKind::Code, "Git 大对象缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".git/lfs/objects") {
        return Some((GroupKind::Code, "Git LFS 对象缓存"));
    }

    // 多段路径规则：Toolchain
    if path_ends_with_rel_segments(norm_path, ".cargo/registry") {
        return Some((GroupKind::Toolchain, "Rust 包缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".cargo/git") {
        return Some((GroupKind::Toolchain, "Rust Cargo Git 依赖缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".rustup/tmp") {
        return Some((GroupKind::Toolchain, "Rustup 工具链临时缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".rustup/downloads") {
        return Some((GroupKind::Toolchain, "工具链下载缓存"));
    }
    if path_ends_with_rel_segments(norm_path, "go/pkg/mod") {
        return Some((GroupKind::Toolchain, "Go 模块依赖缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".nvm/.cache") {
        return Some((GroupKind::Toolchain, "NVM 工具链下载缓存"));
    }
    if path_ends_with_rel_segments(norm_path, "conda/pkgs") {
        return Some((GroupKind::Toolchain, "Conda 包缓存"));
    }
    if path_ends_with_rel_segments(norm_path, "pip/wheels") {
        return Some((GroupKind::Toolchain, "Python pip 预编译包缓存"));
    }

    // 多段路径规则：Cache
    if path_ends_with_rel_segments(norm_path, ".gradle/caches") {
        return Some((GroupKind::Cache, "Gradle 构建与依赖缓存"));
    }
    if path_ends_with_rel_segments(norm_path, ".m2/repository") {
        return Some((GroupKind::Cache, "Maven 本地仓库缓存"));
    }
    if norm_path
        .strip_prefix("/var/cache/")
        .is_some_and(|rest| !rest.is_empty())
    {
        return Some((GroupKind::Cache, "系统或应用缓存目录"));
    }

    // 单目录名规则：Cache
    match name {
        ".cache" => return Some((GroupKind::Cache, "应用或工具缓存目录")),
        "__pycache__" => return Some((GroupKind::Cache, "Python 字节码缓存")),
        ".pytest_cache" => return Some((GroupKind::Cache, "Pytest 测试缓存")),
        ".mypy_cache" => return Some((GroupKind::Cache, "Mypy 类型检查缓存")),
        ".ruff_cache" => return Some((GroupKind::Cache, "Ruff 代码检查缓存")),
        ".npm" | ".yarn" | ".pnpm-store" => return Some((GroupKind::Cache, "包管理器缓存")),
        ".parcel-cache" | ".eslintcache" | ".sass-cache" => {
            return Some((GroupKind::Cache, "前端工具缓存目录"));
        }
        _ => {}
    }

    // 单目录名规则：Build
    match name {
        "node_modules" => return Some((GroupKind::Build, "Node.js 依赖目录")),
        "target" | "dist" | "build" | ".next" | ".nuxt" | ".turbo" | ".vite" | "__build__"
        | "obj" => return Some((GroupKind::Build, "构建输出目录")),
        "coverage" | "htmlcov" | ".nyc_output" => {
            return Some((GroupKind::Build, "测试覆盖率产物"));
        }
        _ => {}
    }
    if name
        .strip_prefix("cmake-build-")
        .is_some_and(|suffix| !suffix.is_empty())
    {
        return Some((GroupKind::Build, "CMake 构建输出目录"));
    }

    // 单目录名规则：Toolchain
    match name {
        ".venv" | "venv" => return Some((GroupKind::Toolchain, "Python 虚拟环境")),
        ".tox" => return Some((GroupKind::Toolchain, "Tox 测试虚拟环境")),
        _ => {}
    }

    None
}

/// 确定性常规文件清理规则匹配。
pub(super) fn match_file_rule(
    path: &str,
    name: &str,
    allocated: u64,
    apparent: u64,
    scan_root: &str,
    media_threshold: u64,
) -> Option<(GroupKind, &'static str)> {
    if is_protected_path(path, scan_root) {
        return None;
    }

    if name == ".DS_Store" {
        return Some((GroupKind::Code, "macOS 元数据缓存文件"));
    }

    let lower = name.to_ascii_lowercase();
    if name == "core" || lower.ends_with(".core") {
        return Some((GroupKind::Code, "核心转储文件"));
    }
    if lower.ends_with(".log") {
        return Some((GroupKind::Code, "日志文件"));
    }
    if lower.ends_with(".tmp")
        || lower.ends_with(".bak")
        || lower.ends_with(".swp")
        || lower.ends_with(".swo")
    {
        return Some((GroupKind::Code, "临时/备份文件"));
    }
    if lower.ends_with(".dmp") {
        return Some((GroupKind::Code, "核心转储文件"));
    }

    if apparent >= media_threshold || allocated >= media_threshold {
        if [".mp4", ".mkv", ".mov", ".avi", ".webm"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            return Some((GroupKind::Media, "大体积视频文件"));
        }
        if [".iso", ".img", ".qcow2", ".vmdk"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            return Some((GroupKind::Media, "磁盘镜像文件"));
        }
        if [
            ".tar.gz", ".tar.xz", ".tar.zst", ".tar", ".tgz", ".zip", ".7z", ".rar",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
        {
            return Some((GroupKind::Media, "大体积归档文件"));
        }
    }

    None
}

/// 对候选清理项做祖先去重、精确路径去重、组内排序与 Top-N 截断。
///
/// 汇总字段（`item_count`、`total_allocated`、`total_apparent`）按去重后的
/// 组内完整命中计算，不受 `limit_per_group` 截断影响。
pub(super) fn build_cleanup_groups(
    candidates: Vec<CleanupCandidate>,
    limit_per_group: usize,
) -> Vec<CleanupGroup> {
    // 先借用路径完成去重，再把命中项移入分组，不复制路径字符串。
    let keep: Vec<bool> = {
        let dir_paths: HashSet<&str> = candidates
            .iter()
            .filter(|c| c.item.is_dir)
            .map(|c| normalize_path(&c.item.path))
            .collect();
        let mut seen_paths = HashSet::new();
        candidates
            .iter()
            .map(|candidate| {
                let norm = normalize_path(&candidate.item.path);
                !has_matched_ancestor(norm, &dir_paths) && seen_paths.insert(norm)
            })
            .collect()
    };
    let mut buckets: [Vec<CleanupItem>; 5] = std::array::from_fn(|_| Vec::new());
    for (candidate, keep) in candidates.into_iter().zip(keep) {
        if keep {
            buckets[candidate.group.index()].push(candidate.item);
        }
    }

    let mut groups = Vec::new();
    for kind in GroupKind::ALL {
        let mut items = std::mem::take(&mut buckets[kind.index()]);
        if items.is_empty() {
            continue;
        }
        items.sort_by(|a, b| {
            b.allocated
                .cmp(&a.allocated)
                .then_with(|| b.apparent.cmp(&a.apparent))
                .then_with(|| a.path.cmp(&b.path))
        });

        let item_count = items.len();
        let total_allocated = items
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.allocated));
        let total_apparent = items
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.apparent));
        items.truncate(limit_per_group);

        groups.push(CleanupGroup {
            id: kind.id(),
            total_allocated,
            total_apparent,
            item_count,
            items,
        });
    }

    groups
}

fn has_matched_ancestor(norm_path: &str, dir_paths: &HashSet<&str>) -> bool {
    if norm_path != "/" && dir_paths.contains("/") {
        return true;
    }
    for (idx, ch) in norm_path.char_indices() {
        if ch == '/' && idx > 0 && dir_paths.contains(&norm_path[..idx]) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_candidate(
        group: GroupKind,
        path: &str,
        allocated: u64,
        apparent: u64,
    ) -> CleanupCandidate {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        CleanupCandidate {
            group,
            item: CleanupItem {
                path: Arc::from(path),
                name,
                allocated,
                apparent,
                files: 1,
                is_dir: true,
                reason: "test".to_string(),
            },
        }
    }

    fn file_candidate(
        group: GroupKind,
        path: &str,
        allocated: u64,
        apparent: u64,
    ) -> CleanupCandidate {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        CleanupCandidate {
            group,
            item: CleanupItem {
                path: Arc::from(path),
                name,
                allocated,
                apparent,
                files: 1,
                is_dir: false,
                reason: "test".to_string(),
            },
        }
    }

    #[test]
    fn test_cleanup_rule_cache() {
        let root = "/scan";
        for (path, name) in [
            ("/scan/.cache", ".cache"),
            ("/scan/app/__pycache__", "__pycache__"),
            ("/scan/app/.pytest_cache", ".pytest_cache"),
            ("/scan/app/.mypy_cache", ".mypy_cache"),
            ("/scan/app/.ruff_cache", ".ruff_cache"),
            ("/scan/.npm", ".npm"),
            ("/scan/.yarn", ".yarn"),
            ("/scan/.pnpm-store", ".pnpm-store"),
            ("/scan/.parcel-cache", ".parcel-cache"),
            ("/scan/.eslintcache", ".eslintcache"),
            ("/scan/.sass-cache", ".sass-cache"),
            ("/scan/user/.gradle/caches", "caches"),
            ("/scan/user/.m2/repository", "repository"),
            ("/var/cache/apt", "apt"),
        ] {
            let (group, reason) =
                match_dir_rule(path, name, root).unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Cache, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }
        assert!(match_dir_rule("/var/cache", "cache", root).is_none());
    }

    #[test]
    fn test_cleanup_rule_build() {
        let root = "/scan";
        for (path, name) in [
            ("/scan/web/node_modules", "node_modules"),
            ("/scan/rs/target", "target"),
            ("/scan/web/dist", "dist"),
            ("/scan/web/build", "build"),
            ("/scan/web/.next", ".next"),
            ("/scan/web/.nuxt", ".nuxt"),
            ("/scan/web/.turbo", ".turbo"),
            ("/scan/web/.vite", ".vite"),
            ("/scan/cpp/cmake-build-debug", "cmake-build-debug"),
            ("/scan/cpp/cmake-build-release", "cmake-build-release"),
            (
                "/scan/cpp/cmake-build-relwithdebinfo",
                "cmake-build-relwithdebinfo",
            ),
            ("/scan/app/__build__", "__build__"),
            ("/scan/cs/obj", "obj"),
            ("/scan/app/coverage", "coverage"),
            ("/scan/py/htmlcov", "htmlcov"),
            ("/scan/js/.nyc_output", ".nyc_output"),
        ] {
            let (group, reason) =
                match_dir_rule(path, name, root).unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Build, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }
        assert!(match_dir_rule("/scan/cmake-build-", "cmake-build-", root).is_none());
    }

    #[test]
    fn test_cleanup_rule_toolchain() {
        let root = "/scan";
        for (path, name) in [
            ("/scan/py/.venv", ".venv"),
            ("/scan/py/venv", "venv"),
            ("/scan/py/.tox", ".tox"),
            ("/scan/user/.cargo/registry", "registry"),
            ("/scan/user/.cargo/git", "git"),
            ("/scan/user/.rustup/tmp", "tmp"),
            ("/scan/user/.rustup/downloads", "downloads"),
            ("/scan/user/go/pkg/mod", "mod"),
            ("/scan/user/.nvm/.cache", ".cache"),
            ("/scan/user/conda/pkgs", "pkgs"),
            ("/scan/user/pip/wheels", "wheels"),
        ] {
            let (group, reason) =
                match_dir_rule(path, name, root).unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Toolchain, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }
    }

    #[test]
    fn test_cleanup_rule_code() {
        let root = "/scan";
        for (path, name) in [
            ("/scan/repo/.git/objects/pack", "pack"),
            ("/scan/repo/.git/lfs/objects", "objects"),
        ] {
            let (group, reason) =
                match_dir_rule(path, name, root).unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Code, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }

        for (path, name) in [
            ("/scan/app.log", "app.log"),
            ("/scan/APP.LOG", "APP.LOG"),
            ("/scan/work.tmp", "work.tmp"),
            ("/scan/conf.bak", "conf.bak"),
            ("/scan/.main.rs.swp", ".main.rs.swp"),
            ("/scan/.main.rs.swo", ".main.rs.swo"),
            ("/scan/crash.dmp", "crash.dmp"),
            ("/scan/core", "core"),
            ("/scan/app.core", "app.core"),
            ("/scan/.DS_Store", ".DS_Store"),
        ] {
            let (group, reason) =
                match_file_rule(path, name, 1024, 1024, root, DEFAULT_MEDIA_THRESHOLD)
                    .unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Code, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }
        assert!(
            match_file_rule(
                "/scan/score",
                "score",
                1024,
                1024,
                root,
                DEFAULT_MEDIA_THRESHOLD
            )
            .is_none()
        );
    }

    #[test]
    fn test_cleanup_rule_media_extensions() {
        let root = "/scan";
        let threshold = 1024;
        for ext in [
            "mp4", "mkv", "mov", "avi", "webm", "iso", "img", "qcow2", "vmdk", "tar", "tar.gz",
            "tgz", "tar.xz", "tar.zst", "zip", "7z", "rar",
        ] {
            let name = format!("sample.{ext}");
            let path = format!("/scan/{name}");
            let (group, reason) =
                match_file_rule(&path, &name, threshold, threshold, root, threshold)
                    .unwrap_or_else(|| panic!("missed {path}"));
            assert_eq!(group, GroupKind::Media, "path={path}");
            assert!(!reason.is_empty(), "empty reason for {path}");
        }
    }

    #[test]
    fn test_cleanup_media_threshold_boundary() {
        let root = "/scan";
        let threshold = 4096;
        assert!(
            match_file_rule(
                "/scan/a.mp4",
                "a.mp4",
                threshold - 1,
                threshold - 1,
                root,
                threshold
            )
            .is_none()
        );
        // apparent 达到阈值即命中
        assert_eq!(
            match_file_rule("/scan/a.mp4", "a.mp4", 0, threshold, root, threshold).map(|r| r.0),
            Some(GroupKind::Media)
        );
        // allocated 达到阈值即命中
        assert_eq!(
            match_file_rule("/scan/a.zip", "a.zip", threshold, 0, root, threshold).map(|r| r.0),
            Some(GroupKind::Media)
        );
    }

    #[test]
    fn test_cleanup_protected_paths_and_scan_root() {
        for sys in PROTECTED_SYSTEM_DIRS {
            assert!(is_protected_path(sys, "/scan"));
            let name = sys.rsplit('/').next().unwrap_or(sys);
            assert!(match_dir_rule(sys, name, "/scan").is_none());
        }
        // 扫描根本身即使命名为 build 也不得命中
        assert!(match_dir_rule("/tmp/build", "build", "/tmp/build").is_none());
        assert!(match_dir_rule("/tmp/build/", "build", "/tmp/build").is_none());
        assert!(match_dir_rule("/tmp/build/sub/build", "build", "/tmp/build").is_some());
    }

    #[test]
    fn test_cleanup_ancestor_deduplication() {
        let candidates = vec![
            dir_candidate(GroupKind::Build, "/proj/node_modules", 5000, 4800),
            dir_candidate(GroupKind::Build, "/proj/node_modules/pkg/dist", 1000, 900),
            dir_candidate(
                GroupKind::Cache,
                "/proj/node_modules/pkg/__pycache__",
                500,
                400,
            ),
            file_candidate(GroupKind::Code, "/proj/node_modules/a.log", 200, 200),
            // 非子孙路径（仅前缀相似）不得误过滤
            dir_candidate(GroupKind::Build, "/proj/node_modules_backup/dist", 800, 750),
        ];

        let groups = build_cleanup_groups(candidates, CLEANUP_ITEMS_PER_GROUP_LIMIT);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, "build");
        let paths: Vec<&str> = groups[0].items.iter().map(|i| i.path.as_ref()).collect();
        assert_eq!(
            paths,
            vec!["/proj/node_modules", "/proj/node_modules_backup/dist"]
        );
        assert_eq!(groups[0].item_count, 2);
        assert_eq!(groups[0].total_allocated, 5800);
        assert_eq!(groups[0].total_apparent, 5550);
    }

    #[test]
    fn test_cleanup_group_order_sorting_empty_filtering() {
        let candidates = vec![
            file_candidate(GroupKind::Media, "/m/video.mp4", 20_000, 20_000),
            file_candidate(GroupKind::Code, "/c/b.log", 100, 300),
            file_candidate(GroupKind::Code, "/c/a.log", 100, 300),
            file_candidate(GroupKind::Code, "/c/big.log", 100, 500),
            dir_candidate(GroupKind::Cache, "/k/.cache", 400, 400),
        ];

        let groups = build_cleanup_groups(candidates, CLEANUP_ITEMS_PER_GROUP_LIMIT);
        let ids: Vec<&str> = groups.iter().map(|g| g.id).collect();
        assert_eq!(ids, vec!["cache", "code", "media"]);

        let code_paths: Vec<&str> = groups[1].items.iter().map(|i| i.path.as_ref()).collect();
        assert_eq!(code_paths, vec!["/c/big.log", "/c/a.log", "/c/b.log"]);
    }

    #[test]
    fn test_cleanup_group_top50_truncation_and_totals() {
        let candidates: Vec<CleanupCandidate> = (1..=65u64)
            .map(|i| {
                file_candidate(
                    GroupKind::Code,
                    &format!("/logs/f_{i:02}.log"),
                    i * 10,
                    i * 5,
                )
            })
            .collect();
        let expected_alloc: u64 = (1..=65u64).map(|i| i * 10).sum();
        let expected_apparent: u64 = (1..=65u64).map(|i| i * 5).sum();

        let groups = build_cleanup_groups(candidates, CLEANUP_ITEMS_PER_GROUP_LIMIT);
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(g.id, "code");
        assert_eq!(g.item_count, 65);
        assert_eq!(g.items.len(), CLEANUP_ITEMS_PER_GROUP_LIMIT);
        assert_eq!(g.total_allocated, expected_alloc);
        assert_eq!(g.total_apparent, expected_apparent);
        assert_eq!(g.items[0].allocated, 650);
        assert_eq!(g.items[49].allocated, 160);
    }
}
