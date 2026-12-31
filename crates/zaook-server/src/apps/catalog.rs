//! 应用目录适配器、场景预设 Profile 与零子进程宿主机能力探测。

use std::{
    env, fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::Path,
};

use crate::{
    apps::model::{
        AppAction, AppDescriptor, AppDetailView, AppHealthView, AppInstanceView, AppSummaryView,
        AppVariant, Availability, CapabilityItem, CapabilitySummary, Cardinality, Delivery,
        DesiredState, DriverKind, HealthStatus, ObservedState, Ownership, ProfileDescriptor,
        Requirement, ResourceRequirements, RiskLevel,
    },
    auth::now_unix,
    modules::{ModuleDescriptor, ModuleView},
};
use serde_json::json;

/// 可在应用中心与预设 Profile 中启停的可选内置面板应用。
/// 文件管理、系统运维与实时指标已属核心，不再出现在可选列表。
pub const OPTIONAL_BUILTIN_MODULES: &[&str] =
    &["monitor", "terminal", "network", "docker", "agents"];

pub fn app_id_for_module(module_id: &str) -> String {
    format!("panel.{module_id}")
}

pub fn module_id_from_app_id(app_id: &str) -> Option<&str> {
    app_id.strip_prefix("panel.")
}

pub fn risk_for_module(module_id: &str) -> RiskLevel {
    match module_id {
        "terminal" | "network" | "firewall" | "docker" | "ssh" | "agents" => RiskLevel::Critical,
        "ops" | "files" | "website" | "certificate" | "database" | "syslog" | "mail" => {
            RiskLevel::High
        }
        "monitor" | "sample" => RiskLevel::Low,
        _ => RiskLevel::Low,
    }
}

pub fn map_category(module_id: &str, raw_category: &str) -> String {
    match (module_id, raw_category) {
        (_, "core") => "core",
        ("monitor", _) => "monitor",
        ("ftp", _) => "storage",
        ("firewall" | "ssh" | "terminal" | "syslog", _) => "security",
        (_, "ops") => "system",
        (_, "data") => "database",
        (_, other) => other,
    }
    .to_string()
}

fn builtin_aliases(module_id: &str) -> &'static [&'static str] {
    match module_id {
        "overview" => &["主机信息", "系统信息", "仪表盘", "dashboard"],
        "auth" => &["登录", "会话", "账号", "认证"],
        "audit" => &["操作日志", "操作记录", "审计"],
        "settings" => &["偏好设置", "模块管理", "应用市场", "应用中心"],
        "monitor" => &["cpu", "内存", "磁盘", "流量", "指标", "告警"],
        "ops" => &[
            "进程",
            "端口",
            "系统服务",
            "计划任务",
            "定时任务",
            "systemd",
            "cron",
            "processes",
            "services",
            "ports",
        ],
        "files" => &["文件编辑", "磁盘分析", "磁盘占用", "文件管理器"],
        "terminal" => &["命令行", "shell", "webtty", "终端录制", "会话"],
        "network" => &["网卡", "网络接口", "防火墙"],
        "toolbox" => &[
            "网络检测",
            "端口检测",
            "dns",
            "路由追踪",
            "系统清理",
            "supervisor",
            "进程管理",
        ],
        "docker" => &["docker", "镜像", "数据卷", "compose", "容器网络"],
        "ssh" => &[
            "openssh",
            "sshd",
            "远程登录",
            "公钥",
            "密钥",
            "authorized_keys",
        ],
        "sample" => &["示例", "演示", "demo"],
        "website" => &["nginx", "站点", "静态网站", "反代", "reverse proxy"],
        "certificate" => &["ssl", "tls", "https", "本地 CA", "自动续签"],
        "firewall" => &["ufw", "firewalld", "IP 封禁", "端口转发", "安全体检"],
        "syslog" => &["journalctl", "journald", "/var/log", "日志搜索"],
        "database" => &[
            "mysql",
            "postgresql",
            "pg",
            "postgres",
            "sqlite",
            "关系型数据库",
            "sql",
        ],
        "mail" => &[
            "邮局",
            "聚合邮箱",
            "多账号",
            "收件箱",
            "邮件收发",
            "imap",
            "smtp",
            "postfix",
            "dovecot",
        ],
        "ftp" => &["ftp", "sftp", "文件传输", "vsftpd", "目录权限"],
        "backups" => &["备份还原", "系统备份", "网站备份", "数据库备份", "restore"],
        "agents" => &[
            "agent",
            "多 agent",
            "协作",
            "房间",
            "合并队列",
            "worktree",
            "room",
            "rooms",
            "harness",
        ],
        _ => &[],
    }
}

pub fn builtin_descriptor(d: &ModuleDescriptor) -> AppDescriptor {
    let requirements = d
        .dependencies
        .iter()
        .map(|dep| Requirement::Module {
            id: (*dep).to_string(),
        })
        .collect();
    let aliases = builtin_aliases(d.id);
    let mut tags = Vec::with_capacity(1 + usize::from(d.core) + aliases.len());
    tags.push("builtin".to_string());
    if d.core {
        tags.push("core".to_string());
    }
    tags.extend(aliases.iter().map(|tag| tag.to_string()));
    let variant = AppVariant {
        id: "builtin".to_string(),
        driver: DriverKind::Builtin,
        delivery: Delivery::Builtin {
            module_id: d.id.to_string(),
        },
        supported_os: d.supported_os.iter().map(|s| (*s).to_string()).collect(),
        requirements,
        recommends: Vec::new(),
        conflicts: Vec::new(),
        provides: vec![format!("module.{}", d.id)],
        permissions: d.permissions.iter().map(|s| (*s).to_string()).collect(),
        resources: ResourceRequirements::default(),
        cardinality: Cardinality::Singleton,
        versions: Vec::new(),
        parameter_schema: Vec::new(),
    };
    AppDescriptor {
        id: app_id_for_module(d.id),
        module_id: Some(d.id.to_string()),
        name: d.name.to_string(),
        description: d.description.to_string(),
        category: map_category(d.id, d.category),
        version: d.version.to_string(),
        core: d.core,
        risk: risk_for_module(d.id),
        tags,
        page_slugs: d.page_slugs.iter().map(|s| (*s).to_string()).collect(),
        route_prefixes: d.route_prefixes.iter().map(|s| (*s).to_string()).collect(),
        variants: vec![variant],
    }
}

pub fn adapt_module_view(view: &ModuleView) -> (AppSummaryView, AppInstanceView) {
    let descriptor = builtin_descriptor(&view.descriptor);
    let enabled = view.runtime.enabled;
    let health = AppHealthView {
        status: HealthStatus::from_module_status(view.health.status),
        message: view.health.message.clone(),
        checked_at: view.health.checked_at,
    };
    let desired_state = if enabled {
        DesiredState::Enabled
    } else {
        DesiredState::Absent
    };
    let observed_state = if enabled {
        ObservedState::Running
    } else {
        ObservedState::Disabled
    };
    let available_actions = if view.descriptor.core {
        Vec::new()
    } else if enabled {
        vec![AppAction::Disable]
    } else {
        vec![AppAction::Enable]
    };
    let instance_id = format!("builtin:{}", view.descriptor.id);
    let instance = AppInstanceView {
        id: instance_id.clone(),
        app_id: descriptor.id.clone(),
        variant_id: "builtin".to_string(),
        display_name: descriptor.name.clone(),
        driver: DriverKind::Builtin,
        ownership: Ownership::Builtin,
        desired_state,
        observed_state,
        health: health.clone(),
        version: descriptor.version.clone(),
        config: (*view.runtime.config).clone(),
        updated_at: view.runtime.updated_at,
    };
    let summary = AppSummaryView {
        descriptor,
        availability: Availability::Supported,
        desired_state,
        observed_state,
        ownership: Ownership::Builtin,
        health,
        enabled,
        instance_count: usize::from(enabled),
        primary_instance_id: Some(instance_id),
        available_actions,
        available_versions: Vec::new(),
        update_versions: Vec::new(),
        changelog_url: String::new(),
    };
    (summary, instance)
}

pub fn adapt_module_detail(view: &ModuleView, all: &[ModuleView]) -> AppDetailView {
    let (app, instance) = adapt_module_view(view);
    let module_id = view.descriptor.id;
    let dependencies = view
        .descriptor
        .dependencies
        .iter()
        .map(|dep| app_id_for_module(dep))
        .collect();
    let dependents = all
        .iter()
        .filter(|other| other.descriptor.dependencies.contains(&module_id))
        .map(|other| app_id_for_module(other.descriptor.id))
        .collect();
    let join = |items: &[String]| -> String {
        if items.is_empty() {
            "—".to_string()
        } else {
            items.join(", ")
        }
    };
    let dep_modules: Vec<String> = view
        .descriptor
        .dependencies
        .iter()
        .map(|dep| dep.to_string())
        .collect();
    let slugs: Vec<String> = view
        .descriptor
        .page_slugs
        .iter()
        .map(|s| s.to_string())
        .collect();
    let routes: Vec<String> = view
        .descriptor
        .route_prefixes
        .iter()
        .map(|s| s.to_string())
        .collect();
    let initial_config = json!({
        "driver": "builtin",
        "entries": [
            { "label": "模块 ID", "value": module_id },
            { "label": "分类", "value": app.descriptor.category },
            { "label": "版本", "value": view.descriptor.version },
            { "label": "依赖模块", "value": join(&dep_modules) },
            { "label": "页面标识", "value": join(&slugs) },
            { "label": "路由前缀", "value": join(&routes) },
        ],
        "config_json": (*view.runtime.config).clone(),
    });
    AppDetailView {
        app,
        instances: vec![instance],
        dependents,
        dependencies,
        plugin_ui: None,
        initial_config,
    }
}

pub fn profiles() -> Vec<ProfileDescriptor> {
    vec![
        ProfileDescriptor {
            id: "minimal".to_string(),
            name: "极简模式".to_string(),
            description:
                "仅保留核心底座（实时指标、文件管理、系统运维与审计），所有可选面板应用按需启用，最适合 1C1G 低配 VPS。"
                    .to_string(),
            modules: Vec::new(),
            recommended_apps: Vec::new(),
            is_default: true,
        },
        ProfileDescriptor {
            id: "basic_ops".to_string(),
            name: "基础运维".to_string(),
            description:
                "启用系统监控历史采样与告警（实时指标、进程、端口、服务与计划任务已由核心提供），适合常规 Linux 服务器。"
                    .to_string(),
            modules: vec!["monitor".to_string()],
            recommended_apps: Vec::new(),
            is_default: false,
        },
        ProfileDescriptor {
            id: "web_server".to_string(),
            name: "网站服务器".to_string(),
            description:
                "核心已内置文件管理与系统运维，启用系统监控历史与告警，适合网站与反向代理节点。"
                    .to_string(),
            modules: vec!["monitor".to_string()],
            recommended_apps: vec!["nginx".to_string(), "caddy".to_string()],
            is_default: false,
        },
        ProfileDescriptor {
            id: "docker_host".to_string(),
            name: "容器主机".to_string(),
            description:
                "启用容器管理与系统监控历史告警（若未安装 Docker Engine，可后续在应用中心安装）。"
                    .to_string(),
            modules: vec!["docker".to_string(), "monitor".to_string()],
            recommended_apps: vec!["docker-engine".to_string(), "uptime-kuma".to_string()],
            is_default: false,
        },
        ProfileDescriptor {
            id: "custom".to_string(),
            name: "自定义".to_string(),
            description:
                "自由勾选需要启用的内置面板应用；高风险模块（网页终端、防火墙、多 Agent 协作）默认不勾选。"
                    .to_string(),
            modules: Vec::new(),
            recommended_apps: Vec::new(),
            is_default: false,
        },
    ]
}

fn find_executable(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

fn detect_os_pretty() -> String {
    if let Ok(raw) = fs::read_to_string("/etc/os-release") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                return rest.trim_matches('"').to_string();
            }
        }
    }
    std::env::consts::OS.to_string()
}

pub fn parse_meminfo_mb(raw: &str) -> (u64, u64) {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:")
            && let Some(val) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
        {
            total_kb = val;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:")
            && let Some(val) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
        {
            avail_kb = val;
        }
    }
    (total_kb / 1024, avail_kb / 1024)
}

/// 零子进程探测宿主机能力，适合 1C1G 低配环境高频读取与缓存。
pub fn detect_capabilities() -> CapabilitySummary {
    let (mem_total_mb, mem_available_mb) = fs::read_to_string("/proc/meminfo")
        .map(|s| parse_meminfo_mb(&s))
        .unwrap_or((0, 0));

    let has_systemd = Path::new("/run/systemd/system").is_dir();
    let has_apt = find_executable("apt-get") && find_executable("dpkg");
    let docker_sock = fs::metadata("/var/run/docker.sock").is_ok_and(|m| m.file_type().is_socket());
    let docker_cli = find_executable("docker");
    let has_docker_api = docker_sock || docker_cli;
    let has_compose_v2 = [
        "/usr/libexec/docker/cli-plugins/docker-compose",
        "/usr/lib/docker/cli-plugins/docker-compose",
        "/usr/local/lib/docker/cli-plugins/docker-compose",
    ]
    .iter()
    .any(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0));

    let capabilities = vec![
        CapabilityItem {
            id: "cap.systemd".to_string(),
            available: has_systemd,
            detail: if has_systemd {
                "检测到 systemd 运行时".to_string()
            } else {
                "未检测到 /run/systemd/system".to_string()
            },
        },
        CapabilityItem {
            id: "cap.apt".to_string(),
            available: has_apt,
            detail: if has_apt {
                "检测到 apt-get 与 dpkg".to_string()
            } else {
                "未检测到 APT 软件包管理工具".to_string()
            },
        },
        CapabilityItem {
            id: "cap.docker.api".to_string(),
            available: has_docker_api,
            detail: if docker_sock {
                "已检测到 /var/run/docker.sock".to_string()
            } else if docker_cli {
                "已检测到 docker 可执行文件".to_string()
            } else {
                "未检测到 Docker 引擎".to_string()
            },
        },
        CapabilityItem {
            id: "cap.docker.compose.v2".to_string(),
            available: has_compose_v2,
            detail: if has_compose_v2 {
                "已检测到 Docker Compose V2 插件".to_string()
            } else {
                "未检测到 Docker Compose V2 插件".to_string()
            },
        },
    ];

    CapabilitySummary {
        os: detect_os_pretty(),
        arch: std::env::consts::ARCH.to_string(),
        mem_total_mb,
        mem_available_mb,
        checked_at: now_unix(),
        capabilities,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo_values_in_mib() {
        let sample = "MemTotal:        1048576 kB\nMemFree:          120000 kB\nMemAvailable:     524288 kB\n";
        assert_eq!(parse_meminfo_mb(sample), (1024, 512));
    }

    #[test]
    fn profiles_default_is_minimal_and_safe() {
        let list = profiles();
        assert_eq!(list.len(), 5);
        let defaults: Vec<_> = list.iter().filter(|p| p.is_default).collect();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].id, "minimal");
        assert!(defaults[0].modules.is_empty());
        // 高风险模块与可选多 Agent 不进入任何预设；Docker 仅出现在容器主机预设
        for profile in &list {
            assert!(
                !profile
                    .modules
                    .iter()
                    .any(|m| matches!(m.as_str(), "terminal" | "network" | "agents"))
            );
            if profile.id != "docker_host" {
                assert!(!profile.modules.iter().any(|m| m == "docker"));
            }
            // 核心模块不再出现在预设列表中
            assert!(!profile.modules.iter().any(|m| m == "ops" || m == "files"));
        }
        let basic = list.iter().find(|p| p.id == "basic_ops").unwrap();
        assert_eq!(basic.modules, ["monitor"]);
        assert!(OPTIONAL_BUILTIN_MODULES.contains(&"agents"));
        assert!(!OPTIONAL_BUILTIN_MODULES.contains(&"ops"));
        assert!(!OPTIONAL_BUILTIN_MODULES.contains(&"files"));
    }

    #[test]
    fn market_categories_distinguish_modules_with_shared_source_categories() {
        assert_eq!(map_category("ftp", "data"), "storage");
        assert_eq!(map_category("database", "data"), "database");
        assert_eq!(map_category("network", "network"), "network");
        assert_eq!(map_category("firewall", "network"), "security");
        assert_eq!(map_category("terminal", "ops"), "security");
        assert_eq!(map_category("ops", "ops"), "system");
        assert_eq!(map_category("audit", "core"), "core");
    }
    #[test]
    fn module_app_id_roundtrip() {
        assert_eq!(app_id_for_module("docker"), "panel.docker");
        assert_eq!(module_id_from_app_id("panel.docker"), Some("docker"));
        assert_eq!(module_id_from_app_id("nginx"), None);
    }
}
