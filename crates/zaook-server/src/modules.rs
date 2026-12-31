//! 编译期注册的面板模块。开关只控制新请求，不接管宿主服务或已有会话。
use std::{
    collections::HashMap,
    env, fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    sync::{Arc, LazyLock, RwLock, RwLockReadGuard},
};

use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use rust_i18n::t;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::{
    api::AppState,
    auth::now_unix,
    db::{Db, ModuleStateRow},
    error::AppError,
};

#[derive(Clone, Copy, Serialize)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub version: &'static str,
    pub core: bool,
    // 只用于首次初始化；面板展示的是当前 enabled。
    #[serde(skip_serializing)]
    pub default_enabled: bool,
    pub dependencies: &'static [&'static str],
    pub supported_os: &'static [&'static str],
    pub permissions: &'static [&'static str],
    pub route_prefixes: &'static [&'static str],
    pub page_slugs: &'static [&'static str],
}

#[derive(Serialize)]
pub struct ModuleHealth {
    pub status: &'static str,
    pub message: String,
    pub checked_at: i64,
}

impl ModuleHealth {
    fn new(status: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            checked_at: now_unix(),
        }
    }
}

fn invalid_config() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "module_invalid_config",
        t!("modules.module_invalid_config").to_string(),
    )
}

pub trait PanelModule: Send + Sync {
    fn descriptor(&self) -> ModuleDescriptor;

    fn health_check(&self, state: &AppState) -> ModuleHealth;

    fn default_config(&self) -> Value {
        json!({})
    }

    fn validate_config(&self, cfg: &Value) -> Result<(), AppError> {
        if !cfg.is_object() {
            return Err(invalid_config());
        }
        Ok(())
    }

    fn on_enable(&self, _state: &AppState) -> Result<(), AppError> {
        Ok(())
    }

    fn on_disable(&self, _state: &AppState) -> Result<(), AppError> {
        Ok(())
    }
}

// 不需要专用探针或钩子的内置模块只需声明元数据。
impl PanelModule for ModuleDescriptor {
    fn descriptor(&self) -> ModuleDescriptor {
        *self
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        ModuleHealth::new("healthy", "模块已就绪")
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SUPPORTED_OS: &[&str] = &["debian", "ubuntu"];

static MODULES: &[&dyn PanelModule] = &[
    &ModuleDescriptor {
        id: "overview",
        name: "系统概览",
        description: "查看主机及面板基本信息与实时指标，不受历史采样开关影响",
        category: "core",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &["auth"],
        supported_os: SUPPORTED_OS,
        permissions: &["system.read", "metrics.read"],
        route_prefixes: &[
            "/system/info",
            "/system/backups",
            "/system/check",
            "/system/version",
            "/system/metrics",
            "/ws/metrics",
            "/tasks",
        ],
        page_slugs: &["overview", "monitor"],
    },
    &ModuleDescriptor {
        id: "auth",
        name: "身份认证",
        description: "面板初始化、登录与会话管理",
        category: "core",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &[],
        supported_os: SUPPORTED_OS,
        permissions: &["users.manage", "sessions.manage"],
        route_prefixes: &["/auth", "/onboarding"],
        page_slugs: &[],
    },
    &ModuleDescriptor {
        id: "audit",
        name: "审计日志",
        description: "查询面板操作记录",
        category: "core",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &["auth"],
        supported_os: SUPPORTED_OS,
        permissions: &["audit.read"],
        route_prefixes: &["/audit"],
        page_slugs: &["logs"],
    },
    &ModuleDescriptor {
        id: "settings",
        name: "面板设置",
        description: "管理面板偏好与模块配置",
        category: "core",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &["auth", "audit"],
        supported_os: SUPPORTED_OS,
        permissions: &["settings.manage", "modules.manage"],
        route_prefixes: &["/settings", "/modules", "/apps"],
        page_slugs: &["settings", "modules", "apps"],
    },
    &Monitor,
    &ModuleDescriptor {
        id: "ops",
        name: "系统运维",
        description: "管理进程、端口、系统服务与计划任务",
        category: "ops",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &["auth", "audit"],
        supported_os: SUPPORTED_OS,
        permissions: &[
            "processes.manage",
            "ports.read",
            "services.manage",
            "cron.manage",
            "cron.run",
        ],
        route_prefixes: &["/processes", "/ports", "/services", "/ws/services", "/cron"],
        page_slugs: &["services", "cron", "processes"],
    },
    &ModuleDescriptor {
        id: "files",
        name: "文件管理",
        description: "浏览和编辑文件、分析磁盘占用",
        category: "storage",
        version: VERSION,
        core: true,
        default_enabled: true,
        dependencies: &["auth", "audit"],
        supported_os: SUPPORTED_OS,
        permissions: &["files.read", "files.write"],
        route_prefixes: &["/files"],
        page_slugs: &["files"],
    },
    &Terminal,
    &Network,
    &Docker,
    &Website,
    &Certificate,
    &Database,
    &Mail,
    &Ftp,
    &Backups,
    &Ssh,
    &Firewall,
    &Syslog,
    &Toolbox,
    &ModuleDescriptor {
        id: "agents",
        name: "多 Agent 协作",
        description: "多 Agent 协作工作台：房间、仓库隔离、合并队列与接力上下文",
        category: "agents",
        version: VERSION,
        core: false,
        default_enabled: false,
        dependencies: &["auth", "audit"],
        supported_os: SUPPORTED_OS,
        permissions: &["agents.read", "agents.run", "agents.merge", "agents.manage"],
        route_prefixes: &["/agents", "/ws/rooms"],
        page_slugs: &[
            "agents",
            "agents/rooms",
            "agents/merges",
            "agents/repos",
            "agents/providers",
            "agents/settings",
        ],
    },
    &Sample,
];

struct Monitor;

impl PanelModule for Monitor {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "monitor",
            name: "监控历史与告警",
            description: "管理历史采样、监控配置与告警；停用后仍可查看核心实时指标",
            category: "ops",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth"],
            supported_os: SUPPORTED_OS,
            permissions: &["metrics.read", "monitor.read", "monitor.manage"],
            route_prefixes: &[
                "/system/metrics/history",
                "/system/metrics/config",
                "/system/metrics/alerts",
                "/alerts",
            ],
            page_slugs: &[],
        }
    }

    fn on_enable(&self, state: &AppState) -> Result<(), AppError> {
        state
            .supervisor
            .sync_monitor(true, state.metrics.clone(), state.db.clone());
        Ok(())
    }

    fn on_disable(&self, state: &AppState) -> Result<(), AppError> {
        state
            .supervisor
            .sync_monitor(false, state.metrics.clone(), state.db.clone());
        Ok(())
    }

    fn health_check(&self, state: &AppState) -> ModuleHealth {
        if state.metrics.monitor_enabled() && state.supervisor.is_collector_running() {
            ModuleHealth::new("healthy", "历史采样与告警运行中")
        } else {
            ModuleHealth::new("degraded", "历史采样与告警未运行")
        }
    }
}

struct Terminal;

impl PanelModule for Terminal {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "terminal",
            name: "网页终端",
            description: "管理交互式终端会话与录制",
            category: "ops",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["terminal.execute", "recordings.manage"],
            route_prefixes: &["/terminal", "/ws/terminal"],
            page_slugs: &["terminal"],
        }
    }

    fn on_disable(&self, state: &AppState) -> Result<(), AppError> {
        state.terminal.close_all();
        Ok(())
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        ModuleHealth::new("healthy", "模块已就绪")
    }
}

struct Network;

impl PanelModule for Network {
    fn descriptor(&self) -> ModuleDescriptor {
        static NAME: LazyLock<String> = LazyLock::new(|| t!("network.name").to_string());
        static DESCRIPTION: LazyLock<String> =
            LazyLock::new(|| t!("network.description").to_string());

        ModuleDescriptor {
            id: "network",
            name: &NAME,
            description: &DESCRIPTION,
            category: "network",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["network.read", "firewall.manage"],
            route_prefixes: &["/network"],
            page_slugs: &["network"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        if fs::read_dir("/proc/net").is_err() {
            return ModuleHealth::new("unavailable", t!("network.proc_unavailable"));
        }
        let message = match crate::network::firewall_backend() {
            Some(backend) => t!("network.health_ok", backend = backend),
            None => t!("network.health_no_firewall"),
        };
        ModuleHealth::new("healthy", message)
    }
}

struct Toolbox;

impl PanelModule for Toolbox {
    fn descriptor(&self) -> ModuleDescriptor {
        static NAME: LazyLock<String> = LazyLock::new(|| t!("toolbox.name").to_string());
        static DESCRIPTION: LazyLock<String> =
            LazyLock::new(|| t!("toolbox.description").to_string());

        ModuleDescriptor {
            id: "toolbox",
            name: &NAME,
            description: &DESCRIPTION,
            category: "ops",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["toolbox.read", "toolbox.manage"],
            route_prefixes: &["/toolbox"],
            page_slugs: &["toolbox"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        if crate::toolbox::supervisor_install_plan().is_none() {
            return ModuleHealth::new("unavailable", "缺少 Supervisor 系统软件配方");
        }
        ModuleHealth::new("healthy", "工具箱已就绪")
    }
}

struct Docker;

fn docker_available(socket: &std::path::Path, path: Option<&std::ffi::OsStr>) -> bool {
    fs::metadata(socket).is_ok_and(|m| m.file_type().is_socket())
        || path.is_some_and(|path| {
            env::split_paths(path).any(|dir| {
                fs::metadata(dir.join("docker"))
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        })
}

impl PanelModule for Docker {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "docker",
            name: "容器管理",
            description: "管理容器、镜像、网络、卷与 Compose 项目",
            category: "container",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["docker.manage"],
            route_prefixes: &["/docker", "/ws/docker"],
            page_slugs: &["docker"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        if docker_available(
            std::path::Path::new("/var/run/docker.sock"),
            env::var_os("PATH").as_deref(),
        ) {
            ModuleHealth::new("healthy", "已检测到 Docker 套接字或可执行文件")
        } else {
            ModuleHealth::new(
                "unavailable",
                "未找到 Docker 套接字或可执行文件，请检查 Docker 安装",
            )
        }
    }
}

struct Ssh;

impl PanelModule for Ssh {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "ssh",
            name: "SSH 管理",
            description: "查看 SSH 服务状态、调整 sshd 配置并管理授权公钥",
            category: "network",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["ssh.read", "ssh.manage"],
            route_prefixes: &["/ssh"],
            page_slugs: &["ssh"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        match crate::ssh::health() {
            Some(message) => ModuleHealth::new("healthy", message),
            None => ModuleHealth::new(
                "unavailable",
                "未检测到 sshd 或 SSH 服务，请检查 OpenSSH Server 安装与权限",
            ),
        }
    }
}

/// 按需生成监控问候语，不创建定时器、文件或额外表。重置只需写回默认配置。
struct Sample;

impl PanelModule for Sample {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "sample",
            name: "示例模块",
            description: "演示监控依赖、问候语配置与无损启停",
            category: "example",
            version: VERSION,
            core: false,
            default_enabled: false,
            dependencies: &["monitor"],
            supported_os: SUPPORTED_OS,
            permissions: &["metrics.read"],
            route_prefixes: &["/modules/sample"],
            page_slugs: &[],
        }
    }

    fn default_config(&self) -> Value {
        json!({"greeting": "你好，zaook", "interval_sec": 60})
    }

    fn validate_config(&self, cfg: &Value) -> Result<(), AppError> {
        if !cfg.as_object().is_some_and(|obj| obj.len() == 2)
            || !cfg["greeting"].is_string()
            || !matches!(cfg["interval_sec"].as_u64(), Some(5..=3600))
        {
            return Err(invalid_config());
        }
        Ok(())
    }

    fn on_enable(&self, state: &AppState) -> Result<(), AppError> {
        self.validate_config(&state.modules.read()?["sample"].config)
    }

    fn health_check(&self, state: &AppState) -> ModuleHealth {
        let Ok(states) = state.modules.read() else {
            return ModuleHealth::new("degraded", "无法读取示例配置");
        };
        let cfg = &states["sample"].config;
        ModuleHealth::new(
            "healthy",
            format!(
                "{}，监控间隔 {} 秒",
                cfg["greeting"].as_str().unwrap_or_default(),
                cfg["interval_sec"]
            ),
        )
    }
}

struct Website;

impl PanelModule for Website {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "website",
            name: "网站管理",
            description: "管理 Nginx 站点、静态托管与反向代理",
            category: "web",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &[
                "websites.read",
                "websites.manage",
                "website.read",
                "website.manage",
            ],
            route_prefixes: &["/websites", "/website"],
            page_slugs: &["website"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let status = crate::website::nginx_status(&crate::website::WebsitePaths::from_env());
        if status.available {
            ModuleHealth::new("healthy", format!("已检测到 Nginx {}", status.version))
        } else {
            ModuleHealth::new(
                "unavailable",
                "未检测到 Nginx，请先安装 nginx 后再使用网站管理",
            )
        }
    }
}

struct Certificate;

impl PanelModule for Certificate {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "certificate",
            name: "证书管理",
            description: "发现和上传 TLS 证书、通过本地 CA 签发、绑定站点与自动续签",
            category: "web",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["certificates.read", "certificates.manage"],
            route_prefixes: &["/certificates"],
            page_slugs: &["certificate"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let status = crate::certificate::openssl_status(&crate::certificate::CertPaths::from_env());
        if status.available {
            ModuleHealth::new("healthy", status.version)
        } else {
            ModuleHealth::new(
                "unavailable",
                "未检测到 OpenSSL，请先安装 openssl 后再使用证书管理",
            )
        }
    }
}

struct Firewall;

impl PanelModule for Firewall {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "firewall",
            name: "防火墙管理",
            description: "管理 UFW / firewalld / nftables 规则、Docker 端口卫士、IP 封禁、端口转发与安全体检",
            category: "network",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["firewalls.read", "firewalls.manage"],
            route_prefixes: &["/firewalls", "/firewall", "/security"],
            page_slugs: &["firewall"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        match crate::firewall::health_summary() {
            Some(summary) => ModuleHealth::new("healthy", summary),
            None => ModuleHealth::new(
                "unavailable",
                "无法读取 UFW、firewalld 或 nftables，请检查安装与权限",
            ),
        }
    }
}

struct Syslog;

impl PanelModule for Syslog {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "syslog",
            name: "系统日志",
            description: "查看 journald 与 /var/log 系统日志，支持级别过滤与关键字搜索",
            category: "ops",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["syslog.read", "syslog.manage"],
            route_prefixes: &["/syslogs"],
            page_slugs: &["syslogs"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let (status, message) = crate::syslog::health();
        ModuleHealth::new(status, message)
    }
}

struct Database;

impl PanelModule for Database {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "database",
            name: "数据库管理",
            description: "管理 MySQL / PostgreSQL / SQLite 实例与数据库",
            category: "data",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["databases.read", "databases.manage"],
            route_prefixes: &["/databases"],
            page_slugs: &["database"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let status = crate::database::drivers_status(&crate::database::DatabasePaths::from_env());
        let available: Vec<_> = [
            ("MySQL", status.mysql),
            ("PostgreSQL", status.postgresql),
            ("SQLite", status.sqlite),
        ]
        .into_iter()
        .filter(|(_, driver)| driver.available)
        .map(|(name, driver)| format!("{name} {}", driver.version))
        .collect();
        if available.is_empty() {
            ModuleHealth::new(
                "unavailable",
                "未检测到数据库客户端，请安装 mysql、psql 或 sqlite3",
            )
        } else {
            ModuleHealth::new("healthy", available.join("、"))
        }
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct ModuleRuntimeState {
    pub(crate) enabled: bool,
    // 只读快照共享配置；变更时整体替换，避免在锁内深拷贝 JSON。
    #[serde(serialize_with = "Value::serialize")]
    pub(crate) config: Arc<Value>,
    pub(crate) updated_at: i64,
}

#[derive(Serialize)]
pub struct ModuleView {
    #[serde(flatten)]
    pub(crate) descriptor: ModuleDescriptor,
    #[serde(flatten)]
    pub(crate) runtime: ModuleRuntimeState,
    pub(crate) health: ModuleHealth,
}

struct Mail;

impl PanelModule for Mail {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "mail",
            name: "邮局与聚合邮箱",
            description: "管理本机 Postfix / Dovecot 虚拟域名与邮箱，通过 IMAP / SMTP 聚合多个账号收发邮件",
            category: "mail",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["mail.read", "mail.manage"],
            route_prefixes: &["/mail"],
            page_slugs: &[
                "mail",
                "mail/inbox",
                "mail/drafts",
                "mail/outbox",
                "mail/sent",
                "mail/trash",
                "mail/accounts",
                "mail/local",
            ],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let status = crate::mail::mail_status(&crate::mail::MailPaths::from_env());
        if !status.openssl.available {
            return ModuleHealth::new(
                "unavailable",
                "未检测到 OpenSSL，请先安装 openssl 后再管理本机邮局",
            );
        }
        let mut parts = vec![format!("OpenSSL {}", status.openssl.version)];
        parts.push(if status.postfix.available {
            "Postfix 已安装".to_string()
        } else {
            "Postfix 未检测到".to_string()
        });
        parts.push(if status.dovecot.available {
            "Dovecot 已安装".to_string()
        } else {
            "Dovecot 未检测到".to_string()
        });
        ModuleHealth::new("healthy", parts.join(" · "))
    }
}

struct Ftp;

impl PanelModule for Ftp {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "ftp",
            name: "FTP / SFTP 管理",
            description: "管理 FTP/SFTP 账号、主目录权限与服务状态",
            category: "data",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["ftp.read", "ftp.manage"],
            route_prefixes: &["/ftp"],
            page_slugs: &["ftp"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        let paths = crate::ftp::FtpPaths::from_env();
        let status = crate::ftp::ftp_status(&paths, 0, 0);
        if status.vsftpd.installed {
            ModuleHealth::new(
                "healthy",
                if status.vsftpd.active {
                    "vsftpd 已安装且服务运行中".to_string()
                } else {
                    "vsftpd 已安装，服务未运行".to_string()
                },
            )
        } else {
            ModuleHealth::new(
                "unavailable",
                "未检测到 vsftpd，可通过应用中心安装 vsftpd 系统软件后使用 FTP 服务",
            )
        }
    }
}

struct Backups;

impl PanelModule for Backups {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: "backups",
            name: "备份与恢复",
            description: "创建、下载与恢复系统、网站及数据库备份",
            category: "system",
            version: VERSION,
            core: false,
            default_enabled: true,
            dependencies: &["auth", "audit"],
            supported_os: SUPPORTED_OS,
            permissions: &["backups.read", "backups.manage"],
            route_prefixes: &["/backups"],
            page_slugs: &["backups"],
        }
    }

    fn health_check(&self, _state: &AppState) -> ModuleHealth {
        ModuleHealth::new("healthy", "备份与恢复中心已就绪")
    }
}

struct Entry {
    module: &'static dyn PanelModule,
    descriptor: ModuleDescriptor,
}

impl Entry {
    fn health(&self, state: &AppState, enabled: bool) -> ModuleHealth {
        if enabled {
            self.module.health_check(state)
        } else if self.descriptor.id == "monitor" {
            ModuleHealth::new("disabled", "历史采样、配置与告警已停用，实时指标由核心提供")
        } else {
            ModuleHealth::new("disabled", "模块已停用")
        }
    }

    fn view(&self, state: &AppState, runtime: ModuleRuntimeState) -> ModuleView {
        ModuleView {
            descriptor: self.descriptor,
            health: self.health(state, runtime.enabled),
            runtime,
        }
    }
}

pub enum Change {
    Enable,
    Disable,
    Config(Value),
}

type States = HashMap<String, ModuleRuntimeState>;

pub struct ModuleRegistry {
    entries: Vec<Entry>,
    states: RwLock<States>,
    // 串行化依赖检查、读改写与发布；SQLite 写入期间路由仍可读取上一版状态。
    changes: Mutex<()>,
}

impl ModuleRegistry {
    pub async fn new(db: &Db) -> Result<Self, AppError> {
        let mut rows = db.list_module_states().await?;
        // 全新安装：默认启用核心模块与全部内置应用（示例模块除外）；已有安装：完整保留原有行状态。
        let fresh_install = rows.is_empty();
        let mut entries = Vec::with_capacity(MODULES.len());
        let mut states = HashMap::with_capacity(MODULES.len());
        for &module in MODULES {
            let descriptor = module.descriptor();
            let id = descriptor.id;
            let row = match rows.iter().position(|row| row.id == id) {
                Some(i) => rows.swap_remove(i),
                None => {
                    let default_enabled = if fresh_install {
                        descriptor.core || descriptor.default_enabled
                    } else {
                        descriptor.default_enabled
                    };
                    db.seed_module_state(ModuleStateRow {
                        id: id.to_owned(),
                        enabled: default_enabled,
                        config_json: module.default_config().to_string(),
                        updated_at: now_unix(),
                    })
                    .await?
                }
            };
            let config = serde_json::from_str(&row.config_json)
                .map_err(|e| AppError::Config(format!("module {id}: {e}")))?;
            module.validate_config(&config)?;
            let runtime = ModuleRuntimeState {
                enabled: descriptor.core || row.enabled,
                config: Arc::new(config),
                updated_at: row.updated_at,
            };
            if states.insert(row.id, runtime).is_some() {
                return Err(AppError::Config(format!("duplicate module: {id}")));
            }
            entries.push(Entry { module, descriptor });
        }
        Ok(Self {
            entries,
            states: RwLock::new(states),
            changes: Mutex::new(()),
        })
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, States>, AppError> {
        self.states
            .read()
            .map_err(|_| AppError::Internal("module state lock poisoned".into()))
    }

    fn entry(&self, id: &str) -> Result<&Entry, AppError> {
        self.entries
            .iter()
            .find(|e| e.descriptor.id == id)
            .ok_or_else(|| {
                AppError::api(
                    StatusCode::NOT_FOUND,
                    "module_not_found",
                    t!("modules.module_not_found").to_string(),
                )
            })
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.read()
            .ok()
            .and_then(|states| states.get(id).map(|s| s.enabled))
            .unwrap_or(false)
    }

    pub fn list(&self, state: &AppState) -> Result<Vec<ModuleView>, AppError> {
        self.entries
            .iter()
            .map(|entry| {
                let runtime = self.read()?[entry.descriptor.id].clone();
                Ok(entry.view(state, runtime))
            })
            .collect()
    }

    pub fn view(&self, state: &AppState, id: &str) -> Result<ModuleView, AppError> {
        let entry = self.entry(id)?;
        let runtime = self.read()?[id].clone();
        Ok(entry.view(state, runtime))
    }

    pub fn check(&self, state: &AppState, id: &str) -> Result<ModuleHealth, AppError> {
        let entry = self.entry(id)?;
        let enabled = self.read()?[id].enabled;
        Ok(entry.health(state, enabled))
    }

    pub async fn change(
        &self,
        state: &AppState,
        id: &str,
        change: Change,
    ) -> Result<ModuleView, AppError> {
        let entry = self.entry(id)?;
        let _writer = self.changes.lock().await;
        let mut next = self.read()?[id].clone();
        match change {
            Change::Enable => {
                let states = self.read()?;
                if entry
                    .descriptor
                    .dependencies
                    .iter()
                    .any(|&dep| !states.get(dep).is_some_and(|s| s.enabled))
                {
                    return Err(AppError::api(
                        StatusCode::CONFLICT,
                        "module_dependency_disabled",
                        t!("modules.module_dependency_disabled").to_string(),
                    ));
                }
                drop(states);
                if !next.enabled {
                    entry.module.on_enable(state)?;
                    next.enabled = true;
                }
            }
            Change::Disable => {
                if entry.descriptor.core {
                    return Err(AppError::api(
                        StatusCode::BAD_REQUEST,
                        "module_core_locked",
                        t!("modules.module_core_locked").to_string(),
                    ));
                }
                let states = self.read()?;
                if self.entries.iter().any(|other| {
                    other.descriptor.dependencies.contains(&id)
                        && states[other.descriptor.id].enabled
                }) {
                    return Err(AppError::api(
                        StatusCode::CONFLICT,
                        "module_has_dependents",
                        t!("modules.module_has_dependents").to_string(),
                    ));
                }
                drop(states);
                if next.enabled {
                    entry.module.on_disable(state)?;
                    next.enabled = false;
                }
            }
            Change::Config(config) => {
                entry.module.validate_config(&config)?;
                next.config = Arc::new(config);
            }
        }
        next.updated_at = now_unix();
        state
            .db
            .upsert_module_state(id, next.enabled, &next.config.to_string(), next.updated_at)
            .await?;
        let mut states = self
            .states
            .write()
            .map_err(|_| AppError::Internal("module state lock poisoned".into()))?;
        *states.get_mut(id).expect("registered module") = next.clone();
        drop(states);
        Ok(entry.view(state, next))
    }

    pub(crate) fn guard(&self, path: &str) -> Result<(), AppError> {
        for entry in &self.entries {
            let d = &entry.descriptor;
            if !d.core
                && d.route_prefixes.iter().any(|&prefix| {
                    path.strip_prefix(prefix)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
                && !self.read()?[d.id].enabled
            {
                return Err(AppError::forbidden(
                    "module_disabled",
                    t!("modules.module_disabled").to_string(),
                )
                .with_detail(json!({"module": d.id})));
            }
        }
        Ok(())
    }
}

pub async fn module_guard(
    State(registry): State<Arc<ModuleRegistry>>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    // Router::nest 已剥离 /api/v1；只按路径段匹配，不匹配同名开头的其他模块。
    registry.guard(request.uri().path())?;
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::SocketAddr, path::Path, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    use crate::{auth::sha256_hex, config::Config, metrics::MetricsHub};

    // 使用真实的嵌套路由、会话与中间件；每个测试独占数据库和回环端口。
    struct App {
        state: AppState,
        addr: SocketAddr,
    }

    const SESSION: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";

    impl App {
        async fn new() -> Self {
            let app = Self::new_fresh().await;
            for &module in MODULES {
                let d = module.descriptor();
                if !d.core && d.id != "sample" {
                    let _ = app
                        .state
                        .modules
                        .change(&app.state, d.id, Change::Enable)
                        .await
                        .unwrap();
                }
            }
            app
        }

        async fn new_fresh() -> Self {
            Self::with_proxies(Vec::new()).await
        }

        async fn with_proxies(proxies: Vec<std::net::IpAddr>) -> Self {
            let db = Db::open(Path::new(":memory:")).unwrap();
            let now = now_unix();
            let uid = db
                .create_user("admin".into(), "!".into(), now)
                .await
                .unwrap();
            db.create_session(
                uid,
                sha256_hex("session"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            // 启动会清理录制，不要让测试访问开发环境的 recordings 目录。
            let mut cfg = Config::default();
            cfg.security.trusted_proxies = proxies;
            cfg.storage.db_path = env::temp_dir()
                .join(format!("zaook-modules-{}", crate::auth::random_hex(8)))
                .join("zaook.db");
            let state = AppState::new(cfg, "zaook.toml".into(), db, MetricsHub::new())
                .await
                .unwrap();
            // 与生产启动一致：实时指标采集始终运行，monitor 状态决定持久化与告警。
            state.supervisor.sync_monitor(
                state.modules.is_enabled("monitor"),
                state.metrics.clone(),
                state.db.clone(),
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::panel_access::protect(crate::api_router(state.clone()), &state);
            tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .unwrap()
            });
            Self { state, addr }
        }

        async fn request(
            &self,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
            expected: u16,
        ) -> Value {
            let (_, data) = self
                .exchange(method, &format!("/api/v1{path}"), headers, body, expected)
                .await;
            serde_json::from_str(&data).unwrap()
        }

        async fn exchange(
            &self,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
            expected: u16,
        ) -> (String, String) {
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
                 Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let (head, data) = response.split_once("\r\n\r\n").unwrap();
            assert!(
                head.starts_with(&format!("HTTP/1.1 {expected} ")),
                "{method} {path}: {response}"
            );
            (head.to_owned(), data.to_owned())
        }

        async fn journal_upgrade(
            &self,
            query: &str,
            headers: &str,
            expected: u16,
        ) -> BufReader<TcpStream> {
            self.ws_upgrade(&format!("/ws/services/journal?{query}"), headers, expected)
                .await
        }

        async fn ws_upgrade(
            &self,
            path: &str,
            headers: &str,
            expected: u16,
        ) -> BufReader<TcpStream> {
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let req = format!(
                "GET /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
                 Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut head).await.unwrap(), 0);
            }
            assert!(head.starts_with(&format!("HTTP/1.1 {expected} ")), "{head}");
            reader
        }

        async fn get(&self, path: &str, expected: u16) -> Value {
            self.request("GET", path, SESSION, "", expected).await
        }

        async fn raw_get(&self, path: &str, expected: u16) -> (String, String) {
            let (head, data) = self
                .exchange("GET", &format!("/api/v1{path}"), SESSION, "", expected)
                .await;
            (head.to_ascii_lowercase(), data)
        }

        async fn post(&self, path: &str, expected: u16) -> Value {
            self.request("POST", path, SESSION, "", expected).await
        }

        async fn configure(&self, id: &str, config: &Value, expected: u16) -> Value {
            self.request(
                "PUT",
                &format!("/modules/{id}/config"),
                SESSION,
                &json!({"config": config}).to_string(),
                expected,
            )
            .await
        }
    }

    #[test]
    fn docker_probe_requires_socket_or_executable() {
        use std::os::unix::net::UnixListener;

        let dir = env::temp_dir().join(format!("zaook-docker-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let socket = dir.join("docker.sock");
        let cli = dir.join("docker");
        let path = Some(dir.as_os_str());
        assert!(!docker_available(&socket, path));
        fs::write(&cli, b"").unwrap();
        assert!(!docker_available(&socket, path));
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(docker_available(&socket, path));
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(docker_available(&socket, None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn firewall_cli_routes_and_audit() {
        // 独立测试进程持有环境变量，不在并发测试中改写进程全局环境。
        let Some(dir) = env::var_os("ZAOOK_TEST_FIREWALL_DIR") else {
            let dir = env::temp_dir().join(format!("zaook-fw-cli-{}", crate::auth::random_hex(8)));
            fs::create_dir(&dir).unwrap();
            let script = |name: &str, body: &str| {
                let path = dir.join(name);
                fs::write(
                    &path,
                    format!("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n{body}\n"),
                )
                .unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                path
            };
            let ufw = script(
                "ufw",
                r#"
case "$*" in
  "status numbered")
    if test -f off; then echo 'Status: inactive'; else
      echo 'Status: active'
      if test -f added; then echo '[ 7] 22/tcp ALLOW IN 192.0.2.0/24 # ssh'; fi
    fi;;
  "allow proto tcp from 192.0.2.0/24 to any port 22 comment ssh token=private")
    test "$#" = 11; touch added;;
  "--force delete 7") rm added;;
  "disable") touch off;;
  "--force enable") rm off;;
  "reload") touch reloaded;;
  *) exit 1;;
esac"#,
            );
            let firewalld = script(
                "firewall-cmd",
                r#"
case "$1" in
  --list-all)
    if test -f stopped; then exit 1; fi
    echo 'public (active)'
    echo '  services: http'
    if test -f port; then echo '  ports: 80/tcp'; fi
    echo '  rich rules:'
    echo '    rule port port="53" protocol="udp" drop';;
  --state) echo 'not running' >&2; exit 252;;
  --permanent)
    test "$#" = 2
    case "$2" in
      --add-port=80/tcp) touch port;;
      --remove-port=80/tcp) rm port;;
      --remove-service=http) touch service;;
      '--remove-rich-rule=rule port port="53" protocol="udp" drop') touch rich;;
      *) exit 1;;
    esac;;
  --reload) echo reload >> reloads;;
  *) exit 1;;
esac"#,
            );
            let systemctl = script(
                "systemctl",
                r#"
test "$2" = firewalld
case "$1" in
  stop) touch stopped;;
  start) rm stopped;;
  enable|disable) echo "$1" >> boot;;
  *) exit 1;;
esac"#,
            );
            let result = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "modules::tests::firewall_cli_routes_and_audit",
                    "--nocapture",
                ])
                .env("ZAOOK_TEST_FIREWALL_DIR", &dir)
                .env("ZAOOK_UFW_BIN", ufw)
                .env("ZAOOK_FIREWALLD_BIN", firewalld)
                .env("ZAOOK_NFT_BIN", dir.join("no-nft"))
                .env("ZAOOK_SYSTEMCTL_BIN", systemctl)
                .status()
                .unwrap();
            let completed = dir.join("rich").exists();
            fs::remove_dir_all(dir).unwrap();
            assert!(result.success() && completed);
            return;
        };
        let dir = Path::new(&dir);
        let app = App::new_fresh().await;
        let d = app.state.modules.entry("firewall").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && app.state.modules.is_enabled(d.id));
        app.post("/modules/firewall/disable", 200).await;
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["firewalls.read", "firewalls.manage"]);
        assert_eq!(d.route_prefixes, ["/firewalls", "/firewall", "/security"]);
        assert_eq!(d.page_slugs, ["firewall"]);
        for path in ["/firewalls", "/firewalls/rules/7", "/firewall/docker-guard"] {
            assert_eq!(app.get(path, 403).await["error"]["code"], "module_disabled");
        }
        app.post("/modules/firewall/enable", 200).await;
        add_user_session(&app, "fw_op", "operator", "opsess").await;
        add_user_session(&app, "fw_view", "viewer", "viewsess").await;
        let guard = "/firewall/docker-guard";
        assert_eq!(
            app.request("GET", guard, VIEW_SESSION, "", 200).await["data"]["available"],
            false
        );
        let disabled = r#"{"enabled":false,"ports":[],"allowlist":[],"confirm":false}"#;
        app.request("PUT", guard, VIEW_SESSION, disabled, 403).await;
        assert_eq!(
            app.request("PUT", guard, OP_SESSION, disabled, 400).await["error"]["code"],
            "confirmation_required"
        );
        let list = app
            .request("GET", "/firewalls", VIEW_SESSION, "", 200)
            .await;
        assert_eq!(list["data"]["backend"], "ufw");
        let body = r#"{"action":"allow","protocol":"tcp","port":"22","source":"192.0.2.0/24","comment":"ssh token=private"}"#;
        app.request("POST", "/firewalls/rules", VIEW_SESSION, body, 403)
            .await;
        let added = app
            .request("POST", "/firewalls/rules", OP_SESSION, body, 200)
            .await;
        assert_eq!(added["data"]["rules"][0]["id"], "7");
        app.request("DELETE", "/firewalls/rules/3", OP_SESSION, "", 404)
            .await;
        let deleted = app
            .request("DELETE", "/firewalls/rules/7", OP_SESSION, "", 200)
            .await;
        assert_eq!(deleted["data"]["rules"], json!([]));
        for enabled in [false, true] {
            let body = json!({"enabled": enabled}).to_string();
            let response = app
                .request("POST", "/firewalls/toggle", OP_SESSION, &body, 200)
                .await;
            assert_eq!(response["data"]["active"], enabled);
        }
        app.post("/firewalls/reload", 200).await;
        assert!(dir.join("reloaded").exists());
        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("firewall.".into()))
            .await
            .unwrap();
        assert_eq!(count, 7);
        assert_eq!(
            rows.iter().map(|r| r.action.as_str()).collect::<Vec<_>>(),
            [
                "firewall.reload",
                "firewall.toggle",
                "firewall.toggle",
                "firewall.rule.delete",
                "firewall.rule.delete",
                "firewall.rule.add",
                "firewall.docker_guard.update"
            ]
        );
        assert_eq!(rows[6].result, "failure");
        assert_eq!(rows[4].result, "failure");
        assert_eq!(rows[5].target, "allow 22/tcp from 192.0.2.0/24");
        assert!(!rows[5].detail.contains("private") && rows[5].detail.contains("***"));

        fs::remove_file(dir.join("ufw")).unwrap();
        let body = r#"{"action":"allow","protocol":"tcp","port":"80"}"#;
        let added = app
            .request("POST", "/firewalls/rules", OP_SESSION, body, 200)
            .await;
        assert_eq!(added["data"]["backend"], "firewalld");
        assert_eq!(added["data"]["rules"][1]["id"], "port:80/tcp");
        for id in [
            "port%3A80%2Ftcp",
            "service%3Ahttp",
            "rich%3Arule%20port%20port%3D%2253%22%20protocol%3D%22udp%22%20drop",
        ] {
            app.request(
                "DELETE",
                &format!("/firewalls/rules/{id}"),
                OP_SESSION,
                "",
                200,
            )
            .await;
        }
        assert!(dir.join("service").exists() && !dir.join("port").exists());
        for enabled in [false, true] {
            let body = json!({"enabled": enabled}).to_string();
            let response = app
                .request("POST", "/firewalls/toggle", OP_SESSION, &body, 200)
                .await;
            assert_eq!(response["data"]["available"], true);
            assert_eq!(response["data"]["active"], enabled);
            let health = app.state.modules.check(&app.state, "firewall").unwrap();
            assert_eq!(health.status, "healthy");
            assert!(
                health
                    .message
                    .contains(if enabled { "已启用" } else { "未启用" })
            );
        }
        app.post("/firewalls/reload", 200).await;
        assert_eq!(
            fs::read_to_string(dir.join("boot")).unwrap(),
            "disable\nenable\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("reloads"))
                .unwrap()
                .lines()
                .count(),
            6
        );
        fs::remove_file(dir.join("firewall-cmd")).unwrap();
        assert_eq!(app.get("/firewalls", 200).await["data"]["backend"], "none");
        assert_eq!(
            app.state
                .modules
                .check(&app.state, "firewall")
                .unwrap()
                .status,
            "unavailable"
        );
    }

    #[tokio::test]
    async fn security_loop_routes_guard_dry_run_forwards_and_scan() {
        // 独立子进程持有假防火墙命令与模拟 auth.log，绝不触碰宿主机规则。
        if env::var_os("ZAOOK_TEST_SECURITY_DIR").is_none() {
            let dir = env::temp_dir().join(format!("zaook-sec-cli-{}", crate::auth::random_hex(8)));
            fs::create_dir(&dir).unwrap();
            let script = |name: &str, body: &str| {
                let path = dir.join(name);
                fs::write(
                    &path,
                    format!("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n{body}\n"),
                )
                .unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                path
            };
            let ufw = script(
                "ufw",
                r#"
case "$*" in
  "status numbered")
    echo 'Status: active'
    echo 'Default: deny (incoming), allow (outgoing)'
    if test -f added; then echo '[ 7] 22/tcp ALLOW IN 198.51.100.7 # zaook-ban:1'; fi;;
  "deny from 198.51.100.7 comment zaook-ban:1") touch added;;
  "--force delete 7") rm -f added;;
  *) exit 1;;
esac"#,
            );
            let firewalld = script("firewall-cmd", "exit 1");
            let journalctl = script("journalctl", "exit 1");
            let iptables = script("iptables", "exit 1");
            let auth_log = dir.join("auth.log");
            fs::write(
                &auth_log,
                "Dec 29 10:00:01 host sshd[1]: Failed password for invalid user admin from 198.51.100.7 port 4444 ssh2\n\
                 Dec 29 10:00:02 host sshd[1]: Failed password for root from 198.51.100.7 port 4445 ssh2\n\
                 Dec 29 10:00:03 host sshd[2]: Accepted publickey for ops from 203.0.113.5 port 5000 ssh2\n",
            )
            .unwrap();
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "modules::tests::security_loop_routes_guard_dry_run_forwards_and_scan",
                    "--nocapture",
                ])
                .env("ZAOOK_TEST_SECURITY_DIR", &dir)
                .env("ZAOOK_UFW_BIN", ufw)
                .env("ZAOOK_FIREWALLD_BIN", firewalld)
                .env("ZAOOK_NFT_BIN", dir.join("no-nft"))
                .env("ZAOOK_JOURNALCTL_BIN", journalctl)
                .env("ZAOOK_IPTABLES_BIN", iptables)
                .env("ZAOOK_AUTH_LOG", auth_log)
                .status()
                .unwrap();
            fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }

        let app = App::new().await;
        add_user_session(&app, "sec_op", "operator", "opsess").await;
        add_user_session(&app, "sec_view", "viewer", "viewsess").await;
        assert_eq!(
            app.request("POST", "/firewall/ip-bans", VIEW_SESSION, "{}", 403)
                .await["error"]["code"],
            "forbidden"
        );

        // 防误锁：回环地址与局域网地址一律拒绝，且不写入数据库。
        for ip in ["127.0.0.1", "192.168.1.10", "10.0.0.5", "::1"] {
            let body = format!(r#"{{"ip":"{ip}","confirm":true}}"#);
            let err = app
                .request("POST", "/firewall/ip-bans", OP_SESSION, &body, 400)
                .await;
            assert_eq!(err["error"]["code"], "lockout_guard", "{ip}");
        }
        assert!(
            app.get("/firewall/ip-bans", 200).await["data"]["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // 默认 dry-run：生成待确认计划，不调用系统防火墙。
        let body = r#"{"ip":"198.51.100.7","source":"ssh","reason":"SSH 爆破","failed_count":5}"#;
        let created = app
            .request("POST", "/firewall/ip-bans", OP_SESSION, body, 200)
            .await;
        assert_eq!(created["data"]["dry_run"], true);
        assert_eq!(created["data"]["status"], "pending");
        assert_eq!(created["data"]["ban"]["ip"], "198.51.100.7");
        assert_eq!(
            created["data"]["ban"]["plan"],
            "ufw deny from 198.51.100.7 comment \"zaook-ban:1\""
        );
        let id = created["data"]["ban"]["id"].as_i64().unwrap();

        // 确认后才写入 ufw 规则并标记为 active。
        let confirmed = app
            .request(
                "POST",
                &format!("/firewall/ip-bans/{id}"),
                OP_SESSION,
                "",
                200,
            )
            .await;
        assert_eq!(confirmed["data"]["status"], "active");
        assert_eq!(confirmed["data"]["applied"], true);
        assert_eq!(confirmed["data"]["ban"]["rule_ref"], "ufw:7");

        // SSH 登录失败统计与封禁状态联动。
        let stats = app.get("/ssh/login-failures", 200).await;
        assert_eq!(stats["data"]["total_failed"], 2);
        assert_eq!(stats["data"]["total_success"], 1);
        assert_eq!(stats["data"]["top_ips"][0]["ip"], "198.51.100.7");
        assert_eq!(stats["data"]["top_ips"][0]["banned"], true);

        // 端口转发：受控范围、保留端口与冲突检测。
        assert_eq!(
            app.request(
                "POST",
                "/firewall/forwards",
                OP_SESSION,
                r#"{"listen_port":22,"target_host":"10.0.0.8","target_port":22,"protocol":"tcp"}"#,
                400
            )
            .await["error"]["code"],
            "forward_port_out_of_range"
        );
        assert_eq!(
            app.request(
                "POST",
                "/firewall/forwards",
                OP_SESSION,
                r#"{"listen_port":8080,"target_host":"10.0.0.8","target_port":80,"protocol":"tcp"}"#,
                409
            )
            .await["error"]["code"],
            "protected_port"
        );
        let forward = app
            .request(
                "POST",
                "/firewall/forwards",
                OP_SESSION,
                r#"{"listen_port":18080,"target_host":"10.0.0.8","target_port":80,"protocol":"tcp"}"#,
                200
            )
            .await;
        assert_eq!(forward["data"]["listen_port"], 18080);
        assert_eq!(forward["data"]["applied"], false);
        assert!(
            forward["data"]["plan"]
                .as_str()
                .unwrap()
                .starts_with("iptables -t nat")
        );
        assert_eq!(
            app.request(
                "POST",
                "/firewall/forwards",
                OP_SESSION,
                r#"{"listen_port":18080,"target_host":"10.0.0.8","target_port":81,"protocol":"tcp"}"#,
                409
            )
            .await["error"]["code"],
            "forward_conflict"
        );
        let fid = forward["data"]["id"].as_i64().unwrap();
        app.request(
            "DELETE",
            &format!("/firewall/forwards/{fid}"),
            OP_SESSION,
            "",
            200,
        )
        .await;
        app.request(
            "DELETE",
            &format!("/firewall/ip-bans/{id}"),
            OP_SESSION,
            "",
            200,
        )
        .await;
        assert_eq!(
            app.get("/firewall/ip-bans", 200).await["data"]["items"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // 安全体检：落库并输出评分与检查项。
        let scan = app.post("/security/scan", 200).await;
        assert_eq!(scan["data"]["status"], "completed");
        assert!((0..=100).contains(&scan["data"]["score"].as_i64().unwrap()));
        assert!(!scan["data"]["items"].as_array().unwrap().is_empty());
        assert_eq!(
            app.get("/security/scans", 200).await["data"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let audit = app
            .state
            .db
            .list_audit(1, 50, Some("firewall.ban.".into()))
            .await
            .unwrap();
        assert!(audit.0.iter().any(|row| row.action == "firewall.ban.add"));
        assert!(
            audit
                .0
                .iter()
                .any(|row| row.action == "firewall.ban.confirm")
        );
        assert!(
            audit
                .0
                .iter()
                .any(|row| row.action == "firewall.ban.delete")
        );
    }

    #[tokio::test]
    async fn login_failures_reaching_threshold_create_pending_ban_plan() {
        let app = App::with_proxies(vec!["127.0.0.1".parse().unwrap()]).await;
        let headers = "X-Real-IP: 198.51.100.9\r\nX-Forwarded-For: 203.0.113.77\r\n";
        let body = r#"{"username":"nobody","password":"wrong-password"}"#;
        for attempt in 0..5 {
            let expected = if attempt == 4 { 429 } else { 401 };
            app.request("POST", "/auth/login", headers, body, expected)
                .await;
        }
        let bans = app
            .request(
                "GET",
                "/firewall/ip-bans",
                &format!("{SESSION}{headers}"),
                "",
                200,
            )
            .await;
        let plan = bans["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ban| ban["ip"] == "198.51.100.9")
            .expect("auto ban plan");
        assert_eq!(plan["source"], "login");
        assert_eq!(plan["status"], "pending");
        assert_eq!(plan["failed_count"], 5);
        assert!(plan["plan"].as_str().unwrap().contains("198.51.100.9"));
        let audit = app
            .state
            .db
            .list_audit(1, 50, Some("firewall.ban.auto_plan".into()))
            .await
            .unwrap();
        assert!(
            audit
                .0
                .iter()
                .any(|row| row.action == "firewall.ban.auto_plan")
        );
    }

    #[tokio::test]
    async fn ssh_routes_use_overrides_enforce_permissions_and_audit_only_changes() {
        // 只给独立测试进程传环境变量，不在多线程测试中修改进程环境。
        if env::var_os("ZAOOK_SSH_TEST_DIR").is_none() {
            let dir =
                env::temp_dir().join(format!("zaook-ssh-api-{}", crate::auth::random_hex(12)));
            fs::create_dir(&dir).unwrap();
            let config = dir.join("sshd_config");
            fs::write(&config, "# hidden\nPasswordAuthentication yes\n").unwrap();
            for (name, body) in [
                (
                    "sshd",
                    r#"[ "$1" = -t ] && [ "$2" = -f ] && [ "$3" = "$ZAOOK_SSHD_CONFIG" ]"#,
                ),
                (
                    "systemctl",
                    r#"case "$*" in
"is-active ssh") echo active;;
"reload ssh") exit 0;;
*) exit 1;;
esac"#,
                ),
                ("ssh-keygen", "echo '256 SHA256:test (ED25519)'"),
            ] {
                let path = dir.join(name);
                fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let run = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::ssh_routes_use_overrides_enforce_permissions_and_audit_only_changes"
                    )
                    .split_once("::")
                    .unwrap()
                    .1,
                ])
                .env("ZAOOK_SSH_TEST_DIR", &dir)
                .env("ZAOOK_SSHD_CONFIG", config)
                .env("ZAOOK_SSH_AUTH_KEYS", dir.join(".ssh/authorized_keys"))
                .env("ZAOOK_SSHD_BIN", dir.join("sshd"))
                .env("ZAOOK_SYSTEMCTL_BIN", dir.join("systemctl"))
                .env("ZAOOK_SSH_KEYGEN_BIN", dir.join("ssh-keygen"))
                .output()
                .unwrap();
            fs::remove_dir_all(dir).unwrap();
            let stdout = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }

        let app = App::new_fresh().await;
        let d = app.state.modules.entry("ssh").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && app.state.modules.is_enabled(d.id));
        app.post("/modules/ssh/disable", 200).await;
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["ssh.read", "ssh.manage"]);
        assert_eq!(d.route_prefixes, ["/ssh"]);
        assert_eq!(d.page_slugs, ["ssh"]);
        for path in ["/ssh", "/ssh/keys/0"] {
            assert_eq!(app.get(path, 403).await["error"]["code"], "module_disabled");
        }
        app.post("/modules/ssh/enable", 200).await;
        assert_eq!(
            app.get("/modules/ssh", 200).await["data"]["health"]["status"],
            "healthy"
        );
        add_user_session(&app, "ssh_op", "operator", "opsess").await;
        add_user_session(&app, "ssh_view", "viewer", "viewsess").await;
        let data = app.request("GET", "/ssh", VIEW_SESSION, "", 200).await;
        assert_eq!(data["data"]["service"]["active"], true);
        assert_eq!(
            data["data"]["config_path"],
            env::var("ZAOOK_SSHD_CONFIG").unwrap()
        );
        assert_eq!(
            data["data"]["keys_path"],
            env::var("ZAOOK_SSH_AUTH_KEYS").unwrap()
        );
        let mut settings = data["data"]["settings"].clone();
        for (method, path) in [
            ("POST", "/ssh/keys"),
            ("DELETE", "/ssh/keys/0"),
            ("PUT", "/ssh/settings"),
        ] {
            app.request(method, path, VIEW_SESSION, "{}", 403).await;
        }
        settings["port"] = json!(65536);
        app.request(
            "PUT",
            "/ssh/settings",
            OP_SESSION,
            &settings.to_string(),
            400,
        )
        .await;
        settings["port"] = json!(22);
        settings["password_authentication"] = json!("no");
        let saved = app
            .request(
                "PUT",
                "/ssh/settings",
                OP_SESSION,
                &settings.to_string(),
                200,
            )
            .await;
        assert_eq!(saved["data"]["reload_ok"], true);
        let body = r#"{"key":"ssh-ed25519 YQ== private-comment"}"#;
        app.request("POST", "/ssh/keys", OP_SESSION, body, 200)
            .await;
        app.request("POST", "/ssh/keys", OP_SESSION, body, 409)
            .await;
        let list = app.request("GET", "/ssh", VIEW_SESSION, "", 200).await;
        assert_eq!(list["data"]["settings"], settings);
        assert_eq!(list["data"]["keys"][0]["fingerprint"], "SHA256:test");
        app.request("DELETE", "/ssh/keys/0", OP_SESSION, "", 200)
            .await;
        app.request("DELETE", "/ssh/keys/0", OP_SESSION, "", 404)
            .await;
        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("ssh.".into()))
            .await
            .unwrap();
        assert_eq!(count, 6);
        assert!(
            rows.iter()
                .all(|r| !r.detail.contains("private-comment") && !r.detail.contains("YQ=="))
        );
        let successes: Vec<_> = rows.iter().filter(|r| r.result == "success").collect();
        assert_eq!(
            successes
                .iter()
                .map(|r| r.action.as_str())
                .collect::<Vec<_>>(),
            ["ssh.key.remove", "ssh.key.add", "ssh.settings.update"]
        );
        assert_eq!(
            serde_json::from_str::<Value>(&successes[2].detail).unwrap(),
            json!({"changes": [{"field": "password_authentication", "old": "yes", "new": "no"}]})
        );
    }

    #[tokio::test]
    async fn syslog_is_optional_and_gates_both_read_routes() {
        let app = App::new_fresh().await;
        let registry = &app.state.modules;
        let d = registry.entry("syslog").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && registry.is_enabled(d.id));
        app.post("/modules/syslog/disable", 200).await;
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["syslog.read", "syslog.manage"]);
        assert_eq!(d.route_prefixes, ["/syslogs"]);
        assert_eq!(d.page_slugs, ["syslogs"]);
        for path in ["/syslogs/sources", "/syslogs/query?source=journald"] {
            assert_eq!(app.get(path, 403).await["error"]["code"], "module_disabled");
        }
        app.get("/audit/logs", 200).await;
        app.post("/modules/syslog/enable", 200).await;
        registry.guard("/syslogs/sources").unwrap();
    }

    #[tokio::test]
    async fn network_and_firewall_switch_independently() {
        let app = App::new_fresh().await;
        let registry = &app.state.modules;
        app.post("/modules/firewall/disable", 200).await;
        registry.guard("/network/summary").unwrap();
        assert!(registry.guard("/firewalls").is_err());
        app.post("/modules/network/disable", 200).await;
        assert!(registry.guard("/network/summary").is_err());
        assert!(registry.guard("/firewall/ip-bans").is_err());
        app.post("/modules/firewall/enable", 200).await;
        registry.guard("/firewalls").unwrap();
        assert!(registry.guard("/network/summary").is_err());
        app.post("/modules/network/enable", 200).await;
        registry.guard("/network/summary").unwrap();
    }
    #[tokio::test]
    async fn mail_is_optional_and_manages_domains_mailboxes_with_rollback_safe_files() {
        let dir = env::temp_dir().join(format!("zaook-mail-{}", crate::auth::random_hex(8)));
        fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let openssl = script(
            "openssl",
            "#!/bin/sh\nif [ \"$1\" = \"version\" ]; then echo 'OpenSSL 3.5.5'; exit 0; fi\ncat >/dev/null\necho '$6$salt$hash'\n",
        );
        let postmap = script("postmap", "#!/bin/sh\nexit 0\n");
        let postfix = script("postfix", "#!/bin/sh\nexit 0\n");
        let doveadm = script("doveadm", "#!/bin/sh\nexit 0\n");
        let mail_dir = dir.join("mail");
        // 仅邮局测试读取这些环境变量；测试结束后恢复，避免影响其它用例。
        let keys = [
            ("ZAOOK_MAIL_DIR", mail_dir.clone()),
            ("ZAOOK_OPENSSL_BIN", openssl),
            ("ZAOOK_POSTMAP_BIN", postmap),
            ("ZAOOK_POSTFIX_BIN", postfix),
            ("ZAOOK_DOVEADM_BIN", doveadm),
        ];
        for (key, value) in &keys {
            unsafe { env::set_var(key, value) };
        }

        let app = App::new_fresh().await;
        let d = app.state.modules.entry("mail").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && app.state.modules.is_enabled(d.id));
        app.post("/modules/mail/disable", 200).await;
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["mail.read", "mail.manage"]);
        assert_eq!(d.route_prefixes, ["/mail"]);
        assert_eq!(
            d.page_slugs,
            [
                "mail",
                "mail/inbox",
                "mail/drafts",
                "mail/outbox",
                "mail/sent",
                "mail/trash",
                "mail/accounts",
                "mail/local",
            ]
        );
        assert_eq!(
            app.get("/mail", 403).await["error"]["code"],
            "module_disabled"
        );

        app.post("/modules/mail/enable", 200).await;
        add_user_session(&app, "mail_op", "operator", "opsess").await;
        add_user_session(&app, "mail_viewer", "viewer", "viewsess").await;
        app.request("POST", "/mail/domains", VIEW_SESSION, "{}", 403)
            .await;

        let domain = app
            .request(
                "POST",
                "/mail/domains",
                OP_SESSION,
                &json!({"domain": "Example.com"}).to_string(),
                200,
            )
            .await;
        assert_eq!(domain["data"]["domain"], "example.com");
        let domain_id = domain["data"]["id"].as_i64().unwrap();
        let dup = app
            .request(
                "POST",
                "/mail/domains",
                OP_SESSION,
                &json!({"domain": "example.com"}).to_string(),
                400,
            )
            .await;
        assert_eq!(dup["error"]["code"], "mail_domain_exists");

        let mailbox = app
            .request(
                "POST",
                "/mail/mailboxes",
                OP_SESSION,
                &json!({"domain_id": domain_id, "local_part": "Alice",
                        "password": "secret-pass", "quota_mb": 512})
                .to_string(),
                200,
            )
            .await;
        assert_eq!(mailbox["data"]["local_part"], "alice");
        assert_eq!(mailbox["data"]["domain"], "example.com");
        assert!(mailbox["data"].get("password_hash").is_none());
        let mailbox_id = mailbox["data"]["id"].as_i64().unwrap();

        let domains_text = fs::read_to_string(mail_dir.join("vmail_domains")).unwrap();
        assert!(domains_text.contains("example.com example.com"));
        let mailboxes_text = fs::read_to_string(mail_dir.join("vmail_mailboxes")).unwrap();
        assert!(mailboxes_text.contains(
            "alice@example.com:{SHA512-CRYPT}$6$salt$hash:5000:5000::/var/vmail/example.com/alice::userdb_quota_rule=*:storage=512M"
        ));
        let virtual_text = fs::read_to_string(mail_dir.join("virtual")).unwrap();
        assert!(virtual_text.contains("alice@example.com alice@example.com"));

        let list = app.request("GET", "/mail", VIEW_SESSION, "", 200).await;
        assert_eq!(list["data"]["domains"].as_array().unwrap().len(), 1);
        assert_eq!(list["data"]["mailboxes"].as_array().unwrap().len(), 1);
        assert_eq!(list["data"]["status"]["openssl"]["available"], true);
        assert!(!list.to_string().contains("secret-pass"));
        assert!(!list.to_string().contains("$6$salt$hash"));

        // 域名下仍有邮箱时拒绝删除。
        let in_use = app
            .request(
                "DELETE",
                &format!("/mail/domains/{domain_id}"),
                OP_SESSION,
                "",
                400,
            )
            .await;
        assert_eq!(in_use["error"]["code"], "mail_domain_in_use");
        app.request(
            "DELETE",
            &format!("/mail/mailboxes/{mailbox_id}"),
            VIEW_SESSION,
            "",
            403,
        )
        .await;
        app.request(
            "DELETE",
            &format!("/mail/mailboxes/{mailbox_id}"),
            OP_SESSION,
            "",
            200,
        )
        .await;
        assert!(
            !fs::read_to_string(mail_dir.join("virtual"))
                .unwrap()
                .contains("alice@example.com")
        );
        app.request(
            "DELETE",
            &format!("/mail/domains/{domain_id}"),
            OP_SESSION,
            "",
            200,
        )
        .await;
        let list = app.request("GET", "/mail", VIEW_SESSION, "", 200).await;
        assert!(list["data"]["domains"].as_array().unwrap().is_empty());
        assert!(list["data"]["mailboxes"].as_array().unwrap().is_empty());

        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("mail.".into()))
            .await
            .unwrap();
        assert_eq!(count, 6);
        assert_eq!(
            rows.iter().map(|r| r.action.as_str()).collect::<Vec<_>>(),
            [
                "mail.domain.delete",
                "mail.mailbox.delete",
                "mail.domain.delete",
                "mail.mailbox.create",
                "mail.domain.create",
                "mail.domain.create"
            ]
        );
        assert_eq!(rows[0].result, "success");
        assert_eq!(rows[2].result, "failure");
        assert_eq!(rows[4].result, "failure");
        assert!(
            rows.iter()
                .all(|r| !r.detail.contains("secret-pass") && !r.detail.contains("$6$"))
        );

        for (key, _) in &keys {
            unsafe { env::remove_var(key) };
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backups_module_guards_its_routes_and_keeps_system_backups_compatible() {
        let app = App::new_fresh().await;
        let d = app.state.modules.entry("backups").unwrap().descriptor;
        assert_eq!(d.id, "backups");
        assert_eq!(d.category, "system");
        assert!(!d.core);
        assert_eq!(d.permissions, ["backups.read", "backups.manage"]);
        assert_eq!(d.route_prefixes, ["/backups"]);
        assert_eq!(d.page_slugs, ["backups"]);
        assert_eq!(
            app.get("/system/backups", 200).await["data"]["items"],
            json!([])
        );
        app.post("/modules/backups/disable", 200).await;
        assert_eq!(
            app.get("/backups", 403).await["error"]["code"],
            "module_disabled"
        );
        assert_eq!(
            app.get("/system/backups", 200).await["data"]["items"],
            json!([])
        );
        app.post("/modules/backups/enable", 200).await;
    }

    #[tokio::test]
    async fn ftp_is_optional_and_manages_accounts_status_and_audit() {
        let dir = env::temp_dir().join(format!("zaook-ftp-{}", crate::auth::random_hex(8)));
        let root = dir.join("root");
        fs::create_dir_all(&root).unwrap();
        let keys = [
            ("ZAOOK_FTP_ROOT", root.clone()),
            ("ZAOOK_FTP_VSFTPD_BIN", dir.join("missing-vsftpd")),
        ];
        for (key, value) in &keys {
            unsafe { env::set_var(key, value) };
        }

        let app = App::new_fresh().await;
        let d = app.state.modules.entry("ftp").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && app.state.modules.is_enabled(d.id));
        assert_eq!(d.category, "data");
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["ftp.read", "ftp.manage"]);
        assert_eq!(d.route_prefixes, ["/ftp"]);
        assert_eq!(d.page_slugs, ["ftp"]);
        app.post("/modules/ftp/disable", 200).await;
        assert_eq!(
            app.get("/ftp/accounts", 403).await["error"]["code"],
            "module_disabled"
        );
        assert_eq!(
            app.get("/ftp/status", 403).await["error"]["code"],
            "module_disabled"
        );
        app.post("/modules/ftp/enable", 200).await;
        add_user_session(&app, "ftp_op", "operator", "opsess").await;
        add_user_session(&app, "ftp_viewer", "viewer", "viewsess").await;

        let status = app.get("/ftp/status", 200).await;
        assert_eq!(status["data"]["vsftpd"]["installed"], false);
        assert_eq!(status["data"]["install_plan"]["app_id"], "sys.vsftpd");
        assert_eq!(status["data"]["install_plan"]["action"], "install");
        assert!(
            status["data"]["install_plan"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s.as_str().unwrap().contains("vsftpd"))
        );
        assert_eq!(
            status["data"]["allowed_root"],
            root.to_string_lossy().as_ref()
        );

        app.request("POST", "/ftp/accounts", VIEW_SESSION, "{}", 403)
            .await;
        let traversal = app
            .request(
                "POST",
                "/ftp/accounts",
                OP_SESSION,
                &json!({"username": "alice", "password": "secret-pass",
                        "home_dir": "/etc", "permissions": "read"})
                .to_string(),
                400,
            )
            .await;
        assert_eq!(traversal["error"]["code"], "ftp_home_outside_root");
        let created = app
            .request(
                "POST",
                "/ftp/accounts",
                OP_SESSION,
                &json!({"username": "Alice", "password": "secret-pass",
                        "home_dir": format!("{}/alice", root.display()),
                        "permissions": "write", "allowed_ips": ["10.0.0.0/8"], "enabled": true})
                .to_string(),
                200,
            )
            .await;
        assert_eq!(created["data"]["username"], "alice");
        assert_eq!(created["data"]["allowed_ips"], json!(["10.0.0.0/8"]));
        assert!(created["data"].get("password_hash").is_none());
        let id = created["data"]["id"].as_i64().unwrap();
        assert!(root.join("alice").is_dir());

        let dup = app
            .request(
                "POST",
                "/ftp/accounts",
                OP_SESSION,
                &json!({"username": "alice", "password": "secret-pass",
                        "home_dir": format!("{}/alice2", root.display()), "permissions": "read"})
                .to_string(),
                400,
            )
            .await;
        assert_eq!(dup["error"]["code"], "ftp_account_exists");

        let updated = app
            .request(
                "PUT",
                &format!("/ftp/accounts/{id}"),
                OP_SESSION,
                &json!({"username": "alice", "password": "",
                        "home_dir": format!("{}/alice", root.display()),
                        "permissions": "read", "allowed_ips": [], "enabled": true})
                .to_string(),
                200,
            )
            .await;
        assert_eq!(updated["data"]["permissions"], "read");
        assert!(
            updated["data"]["allowed_ips"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        let disabled = app
            .request(
                "POST",
                &format!("/ftp/accounts/{id}/disable"),
                OP_SESSION,
                "",
                200,
            )
            .await;
        assert_eq!(disabled["data"]["enabled"], false);
        let enabled = app
            .request(
                "POST",
                &format!("/ftp/accounts/{id}/enable"),
                OP_SESSION,
                "",
                200,
            )
            .await;
        assert_eq!(enabled["data"]["enabled"], true);

        let list = app
            .request("GET", "/ftp/accounts", VIEW_SESSION, "", 200)
            .await;
        assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
        assert!(!list.to_string().contains("secret-pass"));
        let status = app.get("/ftp/status", 200).await;
        assert_eq!(status["data"]["accounts_total"], 1);
        assert_eq!(status["data"]["accounts_enabled"], 1);

        app.request(
            "DELETE",
            &format!("/ftp/accounts/{id}"),
            VIEW_SESSION,
            "",
            403,
        )
        .await;
        app.request(
            "DELETE",
            &format!("/ftp/accounts/{id}"),
            OP_SESSION,
            "",
            200,
        )
        .await;
        assert!(
            app.get("/ftp/accounts", 200).await["data"]["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("ftp.".into()))
            .await
            .unwrap();
        assert_eq!(count, 7);
        assert_eq!(rows.iter().filter(|r| r.result == "success").count(), 5);
        assert!(rows.iter().all(|r| !r.detail.contains("secret-pass")));

        for (key, _) in &keys {
            unsafe { env::remove_var(key) };
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn website_detail_routes_enforce_roles_and_module_state() {
        let app = App::new_fresh().await;
        add_user_session(&app, "site_viewer", "viewer", "viewsess").await;
        let templates = app
            .request("GET", "/website/templates", VIEW_SESSION, "", 200)
            .await;
        assert_eq!(templates["data"][0][0], "WordPress");
        app.request("PUT", "/website/1/config", VIEW_SESSION, "{}", 403)
            .await;
        app.request("GET", "/website/1/logs", VIEW_SESSION, "", 404)
            .await;
        let preview = app.request("POST","/website/preview",SESSION,
            &json!({"name":"demo","domains":["demo.test"],"kind":"static","root_dir":"/srv/demo","settings":{"template":"Laravel"}}).to_string(),200).await;
        assert!(
            preview["data"]
                .as_str()
                .unwrap()
                .contains("index.php?$query_string")
        );
        app.post("/modules/website/disable", 200).await;
        for path in [
            "/website/templates",
            "/website/1/config",
            "/website/1/logs",
            "/websites",
        ] {
            assert_eq!(app.get(path, 403).await["error"]["code"], "module_disabled");
        }
    }
    #[tokio::test]
    async fn database_is_optional_and_gates_nested_routes() {
        let app = App::new_fresh().await;
        let registry = &app.state.modules;
        let d = registry.entry("database").unwrap().descriptor;
        assert!(!d.core && d.default_enabled && registry.is_enabled(d.id));
        app.post("/modules/database/disable", 200).await;
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(d.permissions, ["databases.read", "databases.manage"]);
        assert_eq!(d.route_prefixes, ["/databases"]);
        assert_eq!(d.page_slugs, ["database"]);
        for path in ["/databases", "/databases/1/databases"] {
            assert_eq!(app.get(path, 403).await["error"]["code"], "module_disabled");
        }
    }

    #[tokio::test]
    async fn database_routes_manage_local_files_and_audit_writes_without_credentials() {
        let app = App::new_fresh().await;
        app.post("/modules/database/enable", 200).await;
        add_user_session(&app, "db_op", "operator", "opsess").await;
        add_user_session(&app, "db_viewer", "viewer", "viewsess").await;
        app.request("POST", "/databases", VIEW_SESSION, "{}", 403)
            .await;
        let dir = env::temp_dir().join(format!("zaook-sqlite-{}", crate::auth::random_hex(8)));
        let input = json!({"name":"local", "driver":"sqlite", "database_path":dir});
        let created = app
            .request("POST", "/databases", OP_SESSION, &input.to_string(), 200)
            .await;
        let path = format!("/databases/{}", created["data"]["id"]);
        let databases = format!("{path}/databases");
        let body = r#"{"name":"sample"}"#;
        app.request("POST", &databases, OP_SESSION, body, 200).await;
        assert!(dir.join("sample.db").is_file());
        let list = app.request("GET", &databases, VIEW_SESSION, "", 200).await;
        assert_eq!(list["data"]["items"], json!([{"name":"sample"}]));
        let drop_path = format!("{databases}/sample");
        app.request("DELETE", &drop_path, VIEW_SESSION, "", 403)
            .await;
        app.request("DELETE", &drop_path, OP_SESSION, "", 200).await;
        fs::remove_dir(&dir).unwrap();

        // 只修改实例元数据，不连接远端。
        let remote = json!({"name":"remote","driver":"mysql","host":"localhost",
                            "username":"user","password":"never-log-this"});
        let updated = app
            .request("PUT", &path, OP_SESSION, &remote.to_string(), 200)
            .await;
        assert_eq!(updated["data"]["has_password"], true);
        assert!(updated["data"].get("password").is_none());
        let list = app
            .request("GET", "/databases", VIEW_SESSION, "", 200)
            .await;
        assert_eq!(list["data"]["items"][0], updated["data"]);
        assert!(!list.to_string().contains("never-log-this"));
        app.request("DELETE", &path, OP_SESSION, "", 200).await;
        assert_eq!(app.get(&databases, 404).await["error"]["code"], "not_found");
        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("database.".into()))
            .await
            .unwrap();
        assert_eq!(count, 5);
        assert_eq!(
            rows.iter().map(|r| r.action.as_str()).collect::<Vec<_>>(),
            [
                "database.delete",
                "database.update",
                "database.db.drop",
                "database.db.create",
                "database.create"
            ]
        );
        assert!(
            rows.iter()
                .all(|r| r.result == "success" && !r.detail.contains("never-log-this"))
        );
    }

    #[tokio::test]
    async fn certificate_errors_enforce_permissions_and_keep_pem_out_of_audit() {
        let app = App::new_fresh().await;
        add_user_session(&app, "cert-op", "operator", "opsess").await;
        add_user_session(&app, "cert-viewer", "viewer", "viewsess").await;
        let upload = json!({"name":"demo","cert_pem":"bad-certificate","key_pem":"never-log-this"})
            .to_string();
        for (method, path, body, status) in [
            ("POST", "/certificates/upload", upload.as_str(), 400),
            (
                "POST",
                "/certificates/self-signed",
                r#"{"name":"demo","domains":["bad domain"]}"#,
                400,
            ),
            (
                "PUT",
                "/certificates/1/auto-renew",
                r#"{"auto_renew":true}"#,
                404,
            ),
            ("POST", "/certificates/1/bind", r#"{"website_id":3}"#, 404),
            ("POST", "/certificates/1/renew", "", 404),
            ("DELETE", "/certificates/1", "", 404),
            (
                "POST",
                "/certificates/acme/accounts",
                r#"{"name":"x"}"#,
                400,
            ),
            (
                "POST",
                "/certificates/acme/dns-accounts",
                r#"{"name":"cf","provider":"unknown","credentials":{}}"#,
                400,
            ),
            (
                "POST",
                "/certificates/acme/issue",
                r#"{"name":"demo","domains":["bad domain"],"account_id":1,"challenge":"http-01"}"#,
                400,
            ),
        ] {
            let denied = app.request(method, path, VIEW_SESSION, body, 403).await;
            assert_eq!(denied["error"]["code"], "forbidden");
            let response = app.request(method, path, OP_SESSION, body, status).await;
            assert!(!response.to_string().contains("never-log-this"));
        }
        let (rows, count) = app
            .state
            .db
            .list_audit(1, 20, Some("certificate.".into()))
            .await
            .unwrap();
        assert_eq!(count, 9);
        for row in rows {
            assert_eq!(row.result, "failure");
            assert_eq!(row.actor, "cert-op");
            assert!(
                !row.detail.contains("never-log-this") && !row.detail.contains("bad-certificate")
            );
        }
    }
    #[tokio::test]
    async fn migration_seeds_registry_once_and_restores_custom_state() {
        // 全新安装：核心模块与全部内置应用默认启用（示例模块除外）。
        let app = App::new_fresh().await;
        let db = &app.state.db;
        let schema_epoch = db
            .with_conn(|c| Ok(c.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?))
            .await
            .unwrap();
        assert_eq!(schema_epoch, crate::db::SCHEMA_EPOCH);
        assert_eq!(db.list_module_states().await.unwrap().len(), MODULES.len());
        let list = app.get("/modules", 200).await;
        let items = list["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), MODULES.len());
        for item in items {
            let id = item["id"].as_str().unwrap();
            let default_on = id != "sample" && id != "agents";
            assert_eq!(item["enabled"], default_on, "fresh module {id}");
            assert_eq!(item["version"], VERSION);
            assert!(item["config"].is_object());
            assert!(item["health"]["checked_at"].as_i64().unwrap() > 0);
            assert!(item.get("default_enabled").is_none());
        }
        // 停用 monitor 只拦截历史/配置/告警，实时指标仍由核心提供。
        app.post("/modules/monitor/disable", 200).await;
        app.get("/system/metrics", 200).await;
        assert_eq!(
            app.get("/system/metrics/history", 403).await["error"]["code"],
            "module_disabled"
        );
        app.post("/modules/monitor/enable", 200).await;
        app.get("/system/metrics/history", 200).await;

        let agents = app.get("/modules/agents", 200).await;
        assert_eq!(agents["data"]["enabled"], false);
        assert_eq!(agents["data"]["core"], false);
        assert_eq!(agents["data"]["name"], "多 Agent 协作");
        assert_eq!(agents["data"]["dependencies"], json!(["auth", "audit"]));
        assert_eq!(
            agents["data"]["permissions"],
            json!(["agents.read", "agents.run", "agents.merge", "agents.manage"])
        );
        assert_eq!(
            agents["data"]["route_prefixes"],
            json!(["/agents", "/ws/rooms"])
        );

        // 旧配置保存的启用状态在重启后完整保留。
        let upgraded = App::new().await;
        let en = upgraded.get("/modules/terminal", 200).await;
        assert_eq!(en["data"]["enabled"], true);
        let db = &upgraded.state.db;
        assert_eq!(db.list_module_states().await.unwrap().len(), MODULES.len());
        let terminal = app.get("/modules/terminal", 200).await;
        assert_eq!(terminal["data"]["page_slugs"], json!(["terminal"]));
        assert_eq!(
            terminal["data"]["route_prefixes"],
            json!(["/terminal", "/ws/terminal"])
        );

        let cfg = json!({"sort": "size"});
        db.upsert_module_state("terminal", false, &cfg.to_string(), 123)
            .await
            .unwrap();
        let restored = ModuleRegistry::new(db).await.unwrap();
        let row = db.get_module_state("terminal").await.unwrap().unwrap();
        assert!(!row.enabled);
        assert_eq!(row.updated_at, 123);
        assert_eq!(row.config_json, cfg.to_string());
        let view = restored.view(&app.state, "terminal").unwrap();
        assert_eq!(view.health.status, "disabled");
        assert_eq!(*view.runtime.config, cfg);
    }

    #[tokio::test]
    async fn guard_hot_switches_http_and_websocket_paths_at_segment_boundaries() {
        let app = App::new().await;
        app.get("/system/metrics", 200).await;
        app.post("/modules/monitor/disable", 200).await;
        // 实时指标属于核心：HTTP 与 WebSocket 均不受 monitor 停用影响。
        assert!(app.state.modules.guard("/system/metrics").is_ok());
        assert!(app.state.modules.guard("/ws/metrics").is_ok());
        app.get("/system/metrics?x=1", 200).await;
        app.ws_upgrade("/ws/metrics", SESSION, 101).await;
        for path in [
            "/system/metrics/history",
            "/system/metrics/history/export?range=1h&format=csv",
            "/system/metrics/config",
            "/system/metrics/alerts",
            "/system/metrics/alerts/notify",
            "/alerts/rules",
            "/alerts/channels",
            "/alerts/events",
            "/alerts/snapshots",
        ] {
            let resp = app.get(path, 403).await;
            assert_eq!(resp["error"]["code"], "module_disabled");
            assert_eq!(resp["error"]["detail"]["module"], "monitor");
        }
        let resp = app
            .request("PUT", "/system/metrics/alerts", SESSION, "{}", 403)
            .await;
        assert_eq!(resp["error"]["code"], "module_disabled");
        let resp = app
            .request("PUT", "/system/metrics/alerts/notify", SESSION, "{}", 403)
            .await;
        assert_eq!(resp["error"]["code"], "module_disabled");
        let resp = app
            .request(
                "POST",
                "/system/metrics/alerts/notify/test",
                SESSION,
                "{}",
                403,
            )
            .await;
        assert_eq!(resp["error"]["code"], "module_disabled");
        app.get("/system/metrics-extra", 404).await;
        app.get("/system/info", 200).await;
        app.post("/modules/monitor/enable", 200).await;
        app.get("/system/metrics/history", 200).await;

        for (id, path) in [
            ("terminal", "/ws/terminal"),
            ("network", "/network/interfaces"),
            ("docker", "/docker/containers"),
            ("agents", "/agents/status"),
            ("agents", "/ws/rooms/demo"),
        ] {
            app.post(&format!("/modules/{id}/disable"), 200).await;
            assert_eq!(app.get(path, 403).await["error"]["detail"]["module"], id);
        }
        assert_eq!(
            app.get("/ws/docker/logs/demo", 403).await["error"]["detail"]["module"],
            "docker"
        );
    }

    #[tokio::test]
    async fn journal_authenticates_before_upgrade_and_checks_unit_afterwards() {
        let app = App::new().await;
        app.journal_upgrade("unit=ssh.service", "", 401).await;
        for (query, headers) in [("unit=-bad.service", SESSION), ("token=session", "")] {
            let mut ws = app.journal_upgrade(query, headers, 101).await;
            assert_eq!(ws.read_u8().await.unwrap(), 0x81);
            let len = ws.read_u8().await.unwrap();
            assert!(len < 126);
            let mut payload = vec![0; len as usize];
            ws.read_exact(&mut payload).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&payload).unwrap(),
                json!({"error":"invalid_unit","message":"服务名不合法"})
            );
            assert_eq!(ws.read_u8().await.unwrap(), 0x88);
        }
        // 系统运维已转为核心：不可停用，服务日志 WebSocket 始终可用。
        let denied = app.post("/modules/ops/disable", 400).await;
        assert_eq!(denied["error"]["code"], "module_core_locked");
        app.journal_upgrade("unit=ssh.service", SESSION, 101).await;
    }

    #[tokio::test]
    async fn cron_validation_requires_login_csrf_and_core_ops() {
        let app = App::new().await;
        let path = "/cron/validate";
        let body = r##"{"content":"# test\r\n61 * * * * x\r\n\n@foo x"}"##;
        app.request("POST", path, "", body, 401).await;
        let cookie = "Cookie: zaook_session=session\r\n";
        let denied = app.request("POST", path, cookie, body, 403).await;
        assert_eq!(denied["error"]["code"], "csrf_failed");
        assert_eq!(
            app.request("POST", path, SESSION, body, 200).await,
            json!({"data": {"valid": false, "errors": [
                {"line": 2, "message": "分钟字段非法：61 超出范围 0-59"},
                {"line": 4, "message": "不支持的 @ 指令"}
            ]}})
        );
        assert_eq!(
            app.request(
                "POST",
                path,
                SESSION,
                r#"{"content":"0 3 * * mon /bin/backup"}"#,
                200
            )
            .await,
            json!({"data": {"valid": true, "errors": []}})
        );
        // 系统运维已转为核心：不可停用，计划任务校验始终可用。
        let denied = app.post("/modules/ops/disable", 400).await;
        assert_eq!(denied["error"]["code"], "module_core_locked");
        let ok = app.request("POST", path, SESSION, body, 200).await;
        assert_eq!(ok["data"]["valid"], false);
    }

    #[tokio::test]
    async fn metrics_history_export_returns_csv_and_json_downloads() {
        let app = App::new().await;
        let (head, body) = app
            .raw_get("/system/metrics/history/export?range=6h&format=csv", 200)
            .await;
        assert!(head.contains("content-type: text/csv; charset=utf-8"));
        assert!(head.contains("content-disposition: attachment; filename=\"zaook-metrics-6h-"));
        assert!(body.starts_with("ts,cpu_percent,mem_used_bytes,mem_total_bytes,load1,"));
        assert_eq!(body.lines().count(), 1);

        let (head, body) = app
            .raw_get("/system/metrics/history/export?format=json", 200)
            .await;
        assert!(head.contains("content-type: application/json; charset=utf-8"));
        assert!(head.contains("content-disposition: attachment; filename=\"zaook-metrics-1h-"));
        let data: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(data["range"], "1h");
        assert_eq!(data["points"], json!([]));

        let err = app
            .get("/system/metrics/history/export?range=2h", 400)
            .await;
        assert_eq!(err["error"]["code"], "invalid_export");
        let err = app
            .get("/system/metrics/history/export?format=xml", 400)
            .await;
        assert_eq!(err["error"]["code"], "invalid_export");
    }

    #[tokio::test]
    async fn metrics_history_accepts_only_supported_ranges() {
        let app = App::new().await;
        for (suffix, range, seconds) in [
            ("", "1h", 3600),
            ("?range=1h", "1h", 3600),
            ("?range=6h", "6h", 21_600),
            ("?range=24h", "24h", 86_400),
            ("?range=7d", "7d", 7 * 86_400),
            ("?range=30d", "30d", 30 * 86_400),
        ] {
            let body = app
                .get(&format!("/system/metrics/history{suffix}"), 200)
                .await;
            let data = &body["data"];
            assert_eq!(data["range"], range);
            assert_eq!(data["points"], json!([]));
            assert_eq!(
                data["to_ts"].as_i64().unwrap() - data["from_ts"].as_i64().unwrap(),
                seconds
            );
        }
        let body = app.get("/system/metrics/history?range=2h", 400).await;
        assert_eq!(body["error"]["code"], "invalid_range");
        assert_eq!(
            body["error"]["message"],
            "不支持的时间范围，可选 1h / 6h / 24h / 7d / 30d"
        );
    }

    #[tokio::test]
    async fn metrics_config_validates_persists_and_audits() {
        let app = App::new().await;
        let path = "/system/metrics/config";
        let defaults = json!({ "persist_interval_secs": 5, "retention_days": 1 });
        assert_eq!(app.get(path, 200).await["data"], defaults);

        for bad in [
            json!({ "persist_interval_secs": 4, "retention_days": 1 }),
            json!({ "persist_interval_secs": 301, "retention_days": 1 }),
            json!({ "persist_interval_secs": 10, "retention_days": 0 }),
            json!({ "persist_interval_secs": 10, "retention_days": 31 }),
            json!({ "extra": true }),
        ] {
            let resp = app
                .request("PUT", path, SESSION, &bad.to_string(), 400)
                .await;
            assert_eq!(resp["error"]["code"], "invalid_metrics_config");
        }

        let updated = json!({ "persist_interval_secs": 15, "retention_days": 7 });
        let resp = app
            .request("PUT", path, SESSION, &updated.to_string(), 200)
            .await;
        assert_eq!(resp["data"], updated);
        assert_eq!(app.get(path, 200).await["data"], updated);

        let restored = MetricsHub::new();
        restored.load_alerts(&app.state.db).await;
        assert_eq!(json!(restored.history_config()), updated);

        let (logs, total) = app
            .state
            .db
            .list_audit(1, 20, Some("settings.metrics".into()))
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(logs[0].target, "metrics.history.config");
        assert_eq!(logs[0].actor, "admin");
        assert_eq!(logs[0].result, "success");
        assert_eq!(
            serde_json::from_str::<Value>(&logs[0].detail).unwrap(),
            updated
        );
    }

    #[tokio::test]
    async fn alerts_validate_persist_and_audit_new_settings() {
        let app = App::new().await;
        let path = "/system/metrics/alerts";
        let defaults = json!({
            "enabled": false, "cpu_percent": 90.0, "memory_percent": 90.0, "disk_percent": 90.0
        });
        assert_eq!(
            app.get(path, 200).await["data"],
            json!({
                "config": defaults, "active": [], "recent": []
            })
        );
        for (key, bad) in [
            ("enabled", json!(1)),
            ("cpu_percent", json!(0)),
            ("memory_percent", json!(100.1)),
            ("disk_percent", json!(-1)),
            ("memory_percent", json!("90")),
            ("disk_percent", Value::Null),
        ] {
            let mut body = defaults.clone();
            if bad.is_null() {
                body.as_object_mut().unwrap().remove(key);
            } else {
                body[key] = bad;
            }
            let resp = app
                .request("PUT", path, SESSION, &body.to_string(), 400)
                .await;
            assert_eq!(resp["error"]["code"], "invalid_alerts_config");
        }
        let db = &app.state.db;
        assert!(db.get_setting("alerts.config").await.unwrap().is_none());
        let config = json!({
            "enabled": true, "cpu_percent": 1.0, "memory_percent": 82.5, "disk_percent": 100.0
        });
        let resp = app
            .request(
                "PUT",
                path,
                SESSION,
                r#"{"enabled":true,"cpu_percent":1,"memory_percent":82.5,"disk_percent":100}"#,
                200,
            )
            .await;
        assert_eq!(resp["data"]["config"], config);
        assert_eq!(app.get(path, 200).await["data"], resp["data"]);
        let restored = MetricsHub::new();
        restored.load_alerts(db).await;
        assert_eq!(json!(restored.alerts(db).await.unwrap())["config"], config);
        let (logs, total) = db
            .list_audit(1, 20, Some("settings.alerts".into()))
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(logs[0].target, "alerts.config");
        assert_eq!(logs[0].actor, "admin");
        assert_eq!(logs[0].result, "success");
        assert_eq!(
            serde_json::from_str::<Value>(&logs[0].detail).unwrap(),
            config
        );
    }

    #[tokio::test]
    async fn alert_notify_settings_validate_persist_and_redact_audit() {
        let app = App::new().await;
        let path = "/system/metrics/alerts/notify";
        let defaults = json!({
            "recovery": true,
            "repeat_secs": 1800,
            "duration_secs": 60,
            "quiet_enabled": false,
            "quiet_start": "",
            "quiet_end": "",
            "daily_limit": 0,
            "channels": []
        });
        let initial = app.get(path, 200).await;
        assert_eq!(initial["data"]["config"], defaults);
        assert_eq!(initial["data"]["events"], json!([]));

        for bad in [
            json!({ "calculation": 1 }),
            json!({ "repeat_secs": 90000 }),
            json!({ "duration_secs": 3601 }),
            json!({ "daily_limit": 10_001 }),
            json!({ "quiet_enabled": true, "quiet_start": "23:00", "quiet_end": "23:00" }),
            json!({ "channels": [{ "id": "c1", "name": "x", "kind": "telegram", "token": "t" }] }),
            json!({ "channels": [{ "id": "c1", "name": "x", "kind": "webhook", "url": "ftp://x" }] }),
            json!({ "channels": [
                { "id": "dup", "name": "a", "kind": "ntfy", "target": "t" },
                { "id": "dup", "name": "b", "kind": "ntfy", "target": "t" }
            ] }),
        ] {
            let resp = app
                .request("PUT", path, SESSION, &bad.to_string(), 400)
                .await;
            assert_eq!(resp["error"]["code"], "invalid_notify_config");
        }
        let db = &app.state.db;
        assert!(db.get_setting("alerts.notify").await.unwrap().is_none());

        let body = json!({
            "recovery": false,
            "repeat_secs": 300,
            "duration_secs": 30,
            "quiet_enabled": true,
            "quiet_start": "23:00",
            "quiet_end": "07:00",
            "daily_limit": 50,
            "channels": [
                {
                    "id": "tg1", "name": "运维群", "kind": "telegram", "enabled": true,
                    "url": "", "token": "SECRET-TOKEN", "target": "-100"
                },
                {
                    "id": "nt1", "name": "ntfy", "kind": "ntfy", "enabled": false,
                    "url": "", "token": "", "target": "zaook"
                }
            ]
        });
        let resp = app
            .request("PUT", path, SESSION, &body.to_string(), 200)
            .await;
        assert_eq!(resp["data"]["config"], body);
        assert_eq!(resp["data"]["events"], json!([]));
        assert_eq!(app.get(path, 200).await["data"]["config"], body);

        let restored = MetricsHub::new();
        restored.load_alerts(db).await;
        assert_eq!(json!(restored.notify_config()), body);

        let (logs, total) = db
            .list_audit(1, 20, Some("settings.alerts.notify".into()))
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(logs[0].target, "alerts.notify");
        assert_eq!(logs[0].actor, "admin");
        assert_eq!(logs[0].result, "success");
        let detail: Value = serde_json::from_str(&logs[0].detail).unwrap();
        assert_eq!(detail["channels"][0]["id"], "tg1");
        assert_eq!(detail["channels"][0]["kind"], "telegram");
        assert!(!logs[0].detail.contains("SECRET-TOKEN"));

        let resp = app
            .request(
                "POST",
                "/system/metrics/alerts/notify/test",
                SESSION,
                r#"{"kind":"webhook","url":"ftp://bad"}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "invalid_notify_config");
    }

    #[tokio::test]
    async fn ops_batch_actions_validate_details_and_port_routes() {
        let app = App::new().await;
        // 单进程详情
        let detail = app.get("/processes/1", 200).await;
        assert_eq!(detail["data"]["pid"], 1);
        assert!(detail["data"]["thread_list"].is_array());
        assert!(detail["data"]["fd_list"].is_array());
        assert!(detail["data"]["cpus_allowed"].is_array());
        let gone = app.get("/processes/99999999", 404).await;
        assert_eq!(gone["error"]["code"], "process_not_found");

        // 批量信号：需要确认、信号白名单与目标数量
        for (body, code) in [
            (
                json!({"signal":"TERM","confirm":false,"targets":[{"pid":1,"start_ticks":0}]}),
                "confirm_required",
            ),
            (
                json!({"signal":"BOGUS","confirm":true,"targets":[{"pid":1,"start_ticks":0}]}),
                "invalid_signal",
            ),
            (
                json!({"signal":"TERM","confirm":true,"targets":[]}),
                "invalid_targets",
            ),
        ] {
            let resp = app
                .request("POST", "/processes/signal", SESSION, &body.to_string(), 400)
                .await;
            assert_eq!(resp["error"]["code"], code);
        }

        // renice / affinity 参数校验
        let resp = app
            .request(
                "POST",
                "/processes/1/nice",
                SESSION,
                r#"{"nice":30,"confirm":true}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "invalid_nice");
        let resp = app
            .request(
                "POST",
                "/processes/1/nice",
                SESSION,
                r#"{"nice":0,"confirm":false}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "confirm_required");
        let resp = app
            .request(
                "POST",
                "/processes/1/nice",
                SESSION,
                r#"{"nice":0,"start_ticks":0,"confirm":true}"#,
                409,
            )
            .await;
        assert_eq!(resp["error"]["code"], "process_changed");
        let resp = app
            .request(
                "POST",
                "/processes/1/affinity",
                SESSION,
                r#"{"cpus":[],"confirm":true}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "invalid_cpus");
        let resp = app
            .request(
                "POST",
                "/processes/1/affinity",
                SESSION,
                r#"{"cpus":[9999],"confirm":true}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "invalid_cpus");

        // 端口连接与断开校验
        let conns = app.get("/ports/1/connections", 200).await;
        assert!(conns["data"]["items"].is_array());
        let resp = app
            .request(
                "POST",
                "/ports/0/disconnect",
                SESSION,
                r#"{"confirm":true}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "invalid_port");
        let resp = app
            .request(
                "POST",
                "/ports/80/disconnect",
                SESSION,
                r#"{"confirm":false}"#,
                400,
            )
            .await;
        assert_eq!(resp["error"]["code"], "confirm_required");

        // 文件占用
        let resp = app.get("/processes/occupying?path=relative", 400).await;
        assert_eq!(resp["error"]["code"], "invalid_path");
        let resp = app
            .get(
                "/processes/occupying?path=/definitely/not/exists/zaook",
                404,
            )
            .await;
        assert_eq!(resp["error"]["code"], "path_not_found");
        let resp = app
            .get("/processes/occupying?path=%2Fproc%2Fself%2Fstatus", 200)
            .await;
        assert!(resp["data"]["items"].is_array());
    }

    #[tokio::test]
    async fn core_modules_cannot_be_disabled() {
        let app = App::new().await;
        for id in ["auth", "settings", "overview", "audit", "files", "ops"] {
            let resp = app.post(&format!("/modules/{id}/disable"), 400).await;
            assert_eq!(resp["error"]["code"], "module_core_locked");
            assert!(app.state.modules.is_enabled(id));
            assert!(
                app.state
                    .db
                    .get_module_state(id)
                    .await
                    .unwrap()
                    .unwrap()
                    .enabled
            );
        }
        // 新转核心的文件管理与系统运维在全新安装即默认启用。
        let fresh = App::new_fresh().await;
        for id in ["files", "ops"] {
            let view = fresh.get(&format!("/modules/{id}"), 200).await;
            assert_eq!(view["data"]["core"], true);
            assert_eq!(view["data"]["enabled"], true);
        }
    }

    #[tokio::test]
    async fn sample_validates_persists_checks_disables_and_resets() {
        let app = App::new().await;
        let initial = app.get("/modules/sample", 200).await;
        assert_eq!(initial["data"]["health"]["status"], "disabled");
        app.get("/modules/sample/jobs", 403).await;
        assert_eq!(
            app.post("/modules/sample/enable", 200).await["data"]["enabled"],
            true
        );
        for cfg in [
            json!({}),
            json!({"greeting": 42, "interval_sec": 60}),
            json!({"greeting": "x", "interval_sec": 4}),
            json!({"greeting": "x", "interval_sec": 3601}),
            json!({"greeting": "x", "interval_sec": 5.5}),
            json!({"greeting": "x", "interval_sec": 60, "extra": true}),
        ] {
            assert_eq!(
                app.configure("sample", &cfg, 400).await["error"]["code"],
                "module_invalid_config"
            );
        }
        assert_eq!(
            app.get("/modules/sample", 200).await["data"]["config"],
            initial["data"]["config"]
        );
        for interval in [5, 3600] {
            let cfg = json!({"greeting": "欢迎", "interval_sec": interval});
            assert_eq!(
                app.configure("sample", &cfg, 200).await["data"]["config"],
                cfg
            );
        }
        let health = app.post("/modules/sample/check", 200).await;
        assert_eq!(health["data"]["status"], "healthy");
        assert!(health["data"]["message"].as_str().unwrap().contains("欢迎"));
        let cfg = json!({"greeting": "欢迎", "interval_sec": 3600});
        let disabled = app.post("/modules/sample/disable", 200).await;
        assert_eq!(disabled["data"]["config"], cfg);
        assert_eq!(
            app.post("/modules/sample/check", 200).await["data"]["status"],
            "disabled"
        );
        let row = app
            .state
            .db
            .get_module_state("sample")
            .await
            .unwrap()
            .unwrap();
        assert!(!row.enabled);
        assert_eq!(
            serde_json::from_str::<Value>(&row.config_json).unwrap(),
            cfg
        );
        assert_eq!(
            app.post("/modules/sample/enable", 200).await["data"]["config"],
            cfg
        );
        app.post("/modules/sample/disable", 200).await;
        let reset = app
            .configure("sample", &initial["data"]["config"], 200)
            .await;
        assert_eq!(reset["data"]["config"], initial["data"]["config"]);
        assert_eq!(reset["data"]["enabled"], false);
    }

    #[tokio::test]
    async fn unknown_module_and_audit_results() {
        let app = App::new().await;
        let missing = app.get("/modules/missing", 404).await;
        assert_eq!(missing["error"]["code"], "module_not_found");
        let missing = app.post("/modules/missing/check", 404).await;
        assert_eq!(missing["error"]["code"], "module_not_found");
        app.post("/modules/terminal/disable", 200).await;
        let invalid = app.configure("terminal", &json!([]), 400).await;
        assert_eq!(invalid["error"]["code"], "module_invalid_config");
        app.configure("terminal", &json!({"text":"never log this"}), 200)
            .await;
        app.post("/modules/terminal/enable", 200).await;
        let (rows, total) = app
            .state
            .db
            .list_audit(1, 20, Some("module.".into()))
            .await
            .unwrap();
        assert_eq!(total, 5);
        let results: Vec<_> = rows
            .iter()
            .map(|r| (r.action.as_str(), r.result.as_str()))
            .collect();
        assert_eq!(
            results,
            [
                ("module.enable", "success"),
                ("module.config", "success"),
                ("module.config", "failure"),
                ("module.disable", "success"),
                ("module.check", "failure"),
            ]
        );
        assert_eq!(rows[1].actor, "admin");
        assert_eq!(rows[1].target, "terminal");
        assert!(!rows[1].detail.contains("never log"));
        assert!(rows[2].detail.contains("module_invalid_config"));
    }

    #[tokio::test]
    async fn dependencies_block_both_invalid_transitions() {
        let app = App::new().await;
        app.post("/modules/monitor/disable", 200).await;
        let blocked = app.post("/modules/sample/enable", 409).await;
        assert_eq!(blocked["error"]["code"], "module_dependency_disabled");
        app.post("/modules/monitor/enable", 200).await;
        app.post("/modules/sample/enable", 200).await;
        let blocked = app.post("/modules/monitor/disable", 409).await;
        assert_eq!(blocked["error"]["code"], "module_has_dependents");
        app.get("/system/metrics", 200).await;
        app.post("/modules/sample/disable", 200).await;
        app.post("/modules/monitor/disable", 200).await;
    }

    #[tokio::test]
    async fn disabled_module_only_closes_its_own_routes() {
        let app = App::new().await;
        app.get("/files/list?path=/", 200).await;
        app.get("/terminal/sessions", 200).await;
        app.get("/docker/summary", 200).await;

        // 文件管理已转为核心：不可停用，路由始终开放。
        let denied = app.post("/modules/files/disable", 400).await;
        assert_eq!(denied["error"]["code"], "module_core_locked");
        app.get("/files/list?path=/", 200).await;

        // 停用终端：只拦截 /terminal 与 /ws/terminal，文件列表照常。
        app.post("/modules/terminal/disable", 200).await;
        let denied = app.get("/terminal/sessions", 403).await;
        assert_eq!(denied["error"]["code"], "module_disabled");
        let denied = app
            .request("POST", "/terminal/sessions", SESSION, "{}", 403)
            .await;
        assert_eq!(denied["error"]["code"], "module_disabled");
        app.get("/files/list?path=/", 200).await;
        app.get("/docker/summary", 200).await;
        app.post("/modules/terminal/enable", 200).await;
        app.get("/terminal/sessions", 200).await;

        // 停用 Docker：/docker 路由 403；普通终端仍可列出；进容器会话被跨模块守卫拒绝。
        app.post("/modules/docker/disable", 200).await;
        let denied = app.get("/docker/summary", 403).await;
        assert_eq!(denied["error"]["code"], "module_disabled");
        app.get("/terminal/sessions", 200).await;
        let denied = app
            .request(
                "POST",
                "/terminal/sessions",
                SESSION,
                r#"{"container":"abc"}"#,
                403,
            )
            .await;
        assert_eq!(denied["error"]["code"], "module_disabled");
        app.post("/modules/docker/enable", 200).await;
    }

    #[tokio::test]
    async fn realtime_metrics_keep_collecting_when_monitor_is_disabled() {
        let app = App::new_fresh().await;
        for _ in 0..100 {
            if !app.state.metrics.snapshot().samples.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let first = app
            .state
            .metrics
            .snapshot()
            .samples
            .last()
            .expect("realtime sample collected")
            .timestamp_ms;

        let overview = app.state.modules.entry("overview").unwrap().descriptor;
        assert!(overview.core && overview.page_slugs.contains(&"monitor"));
        assert!(overview.permissions.contains(&"metrics.read"));
        let disabled = app.post("/modules/monitor/disable", 200).await;
        assert_eq!(disabled["data"]["health"]["status"], "disabled");
        assert_eq!(disabled["data"]["page_slugs"], json!([]));
        assert!(!app.state.metrics.monitor_enabled());
        assert!(app.state.supervisor.is_collector_running());

        // 实时指标属于核心：HTTP 与 WebSocket 接口均保持可用。
        let snap = app.get("/system/metrics", 200).await;
        assert!(snap["data"]["samples"].is_array());
        app.ws_upgrade("/ws/metrics", SESSION, 101).await;

        // monitor 关闭后实时样本仍持续产生。
        let mut grown = false;
        for _ in 0..100 {
            let latest = app
                .state
                .metrics
                .snapshot()
                .samples
                .last()
                .map(|s| s.timestamp_ms);
            if latest.is_some_and(|ts| ts > first) {
                grown = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(grown, "realtime samples should keep arriving");

        for path in [
            "/system/metrics/history",
            "/system/metrics/config",
            "/system/metrics/alerts",
            "/alerts/rules",
        ] {
            let resp = app.get(path, 403).await;
            assert_eq!(resp["error"]["code"], "module_disabled");
            assert_eq!(resp["error"]["detail"]["module"], "monitor");
        }

        app.post("/modules/monitor/enable", 200).await;
        assert!(app.state.metrics.monitor_enabled());
        app.get("/system/metrics/history", 200).await;
    }

    #[tokio::test]
    async fn agents_module_defaults_disabled_and_gates_workbench_routes() {
        let app = App::new_fresh().await;
        let d = app.state.modules.entry("agents").unwrap().descriptor;
        assert_eq!(d.name, "多 Agent 协作");
        assert!(!d.core);
        assert!(!d.default_enabled);
        assert_eq!(d.dependencies, ["auth", "audit"]);
        assert_eq!(
            d.permissions,
            ["agents.read", "agents.run", "agents.merge", "agents.manage"]
        );
        assert_eq!(d.route_prefixes, ["/agents", "/ws/rooms"]);
        assert_eq!(
            d.page_slugs,
            [
                "agents",
                "agents/rooms",
                "agents/merges",
                "agents/repos",
                "agents/providers",
                "agents/settings",
            ]
        );
        assert!(!app.state.modules.is_enabled("agents"));
        for path in ["/agents/rooms", "/ws/rooms/demo"] {
            let resp = app.get(path, 403).await;
            assert_eq!(resp["error"]["code"], "module_disabled");
            assert_eq!(resp["error"]["detail"]["module"], "agents");
        }

        app.post("/modules/agents/enable", 200).await;
        app.get("/agents/rooms", 200).await;
        app.post("/modules/agents/disable", 200).await;
        assert_eq!(
            app.get("/agents/rooms", 403).await["error"]["detail"]["module"],
            "agents"
        );
    }

    #[tokio::test]
    async fn management_routes_require_login_and_cookie_csrf() {
        let app = App::new().await;
        for (method, path) in [
            ("GET", "/modules"),
            ("GET", "/modules/sample"),
            ("POST", "/modules/sample/enable"),
            ("POST", "/modules/sample/disable"),
            ("PUT", "/modules/sample/config"),
            ("POST", "/modules/sample/check"),
            ("GET", "/system/metrics/history"),
            ("GET", "/system/metrics/alerts"),
            ("PUT", "/system/metrics/alerts"),
            ("GET", "/system/metrics/alerts/notify"),
            ("PUT", "/system/metrics/alerts/notify"),
            ("POST", "/system/metrics/alerts/notify/test"),
        ] {
            let resp = app.request(method, path, "", "", 401).await;
            assert_eq!(resp["error"]["code"], "unauthorized");
            if method != "GET" {
                let resp = app
                    .request(method, path, "Cookie: zaook_session=session\r\n", "", 403)
                    .await;
                assert_eq!(resp["error"]["code"], "csrf_failed");
            }
        }
    }

    #[tokio::test]
    async fn concurrent_toggle_and_config_do_not_lose_updates() {
        let app = App::new().await;
        let cfg = json!({"greeting": "并发更新", "interval_sec": 30});
        tokio::join!(
            app.configure("sample", &cfg, 200),
            app.post("/modules/sample/enable", 200),
        );
        let view = app.get("/modules/sample", 200).await;
        assert_eq!(view["data"]["enabled"], true);
        assert_eq!(view["data"]["config"], cfg);
        let row = app
            .state
            .db
            .get_module_state("sample")
            .await
            .unwrap()
            .unwrap();
        assert!(row.enabled);
        assert_eq!(
            serde_json::from_str::<Value>(&row.config_json).unwrap(),
            cfg
        );
    }

    #[tokio::test]
    async fn tasks_routes_require_login_and_cancel_only_running_scans() {
        let app = App::new().await;
        let resp = app.request("GET", "/tasks", "", "", 401).await;
        assert_eq!(resp["error"]["code"], "unauthorized");
        let resp = app.request("POST", "/tasks/clear", "", "", 401).await;
        assert_eq!(resp["error"]["code"], "unauthorized");

        let list = app.get("/tasks", 200).await;
        assert_eq!(list["data"]["items"], json!([]));
        assert_eq!(list["data"]["running"].as_u64(), Some(0));
        assert_eq!(list["data"]["total"].as_u64(), Some(0));

        let handle = app
            .state
            .tasks
            .start("file_upload", "文件上传", "/tmp/zaook.bin");
        let list = app.get("/tasks", 200).await;
        assert_eq!(list["data"]["total"].as_u64(), Some(1));
        assert_eq!(list["data"]["running"].as_u64(), Some(1));
        assert_eq!(
            list["data"]["items"][0]["id"].as_str(),
            Some(handle.id.as_str())
        );
        assert_eq!(list["data"]["items"][0]["cancellable"], json!(false));

        let resp = app.post(&format!("/tasks/{}/cancel", handle.id), 409).await;
        assert_eq!(resp["error"]["code"], "task_not_cancellable");
        let resp = app.post("/tasks/unknown/cancel", 404).await;
        assert_eq!(resp["error"]["code"], "task_not_found");

        app.state.tasks.succeed(&handle.id, "完成");
        let cleared = app.post("/tasks/clear", 200).await;
        assert_eq!(cleared["data"]["cleared"].as_u64(), Some(1));
        let list = app.get("/tasks", 200).await;
        assert_eq!(list["data"]["total"].as_u64(), Some(0));
    }

    #[tokio::test]
    async fn apps_catalog_lists_builtin_apps_and_plans_enable_disable() {
        let app = App::new_fresh().await;
        for id in ["monitor", "ssh", "database", "syslog", "docker"] {
            app.post(&format!("/modules/{id}/disable"), 200).await;
        }
        let list = app.get("/apps?include_core=true", 200).await;
        let items = list["data"]["items"].as_array().unwrap();
        assert!(items.iter().any(|a| a["id"] == "panel.monitor"));
        assert!(items.iter().any(|a| a["id"] == "panel.docker"));
        // 多 Agent 协作作为可选内置应用默认停用，并带高风险标记。
        let agents = items.iter().find(|a| a["id"] == "panel.agents").unwrap();
        assert_eq!(agents["enabled"], false);
        assert_eq!(agents["core"], false);
        assert_eq!(agents["risk"], "critical");
        assert_eq!(agents["category"], "agents");
        let ssh = items.iter().find(|a| a["id"] == "panel.ssh").unwrap();
        assert_eq!(ssh["risk"], "critical");
        assert_eq!(ssh["category"], "security");
        assert_eq!(ssh["enabled"], false);
        let database = items.iter().find(|a| a["id"] == "panel.database").unwrap();
        assert_eq!(database["risk"], "high");
        assert_eq!(database["category"], "database");
        assert_eq!(database["enabled"], false);
        let syslog = items.iter().find(|a| a["id"] == "panel.syslog").unwrap();
        assert_eq!(syslog["risk"], "high");
        assert_eq!(syslog["category"], "security");
        assert_eq!(syslog["enabled"], false);
        let summary = items.iter().find(|a| a["id"] == "panel.docker").unwrap();
        assert_eq!(summary["ownership"], "builtin");
        assert_eq!(summary["enabled"], false);
        assert_eq!(summary["risk"], "critical");
        assert_eq!(summary["variants"][0]["driver"], "builtin");
        assert_eq!(summary["variants"][0]["delivery"]["driver"], "builtin");

        // 未登录不可访问
        let resp = app.request("GET", "/apps", "", "", 401).await;
        assert_eq!(resp["error"]["code"], "unauthorized");

        // 生成启用计划 -> 确认启用
        let plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "panel.monitor", "action": "enable"}).to_string(),
                200,
            )
            .await;
        let plan_data = &plan["data"];
        assert_eq!(plan_data["executable"], true);
        let plan_id = plan_data["plan_id"].as_str().unwrap();
        let digest = plan_data["digest"].as_str().unwrap();
        let exec = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                &format!("{SESSION}Idempotency-Key: k-enable-1\r\n"),
                &json!({"digest": digest, "confirmed": true}).to_string(),
                202,
            )
            .await;
        assert_eq!(exec["data"]["status"], "succeeded");
        let op_id = exec["data"]["operation_id"].as_str().unwrap();
        let op = app.get(&format!("/apps/operations/{op_id}"), 200).await;
        assert_eq!(op["data"]["state"], "succeeded");
        assert_eq!(op["data"]["steps"][2]["state"], "succeeded");
        assert!(app.state.modules.is_enabled("monitor"));
        assert!(app.state.metrics.monitor_enabled());
        assert!(app.state.supervisor.is_collector_running());

        // 幂等键重放不重复执行
        let replay = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                &format!("{SESSION}Idempotency-Key: k-enable-1\r\n"),
                &json!({"digest": digest, "confirmed": true}).to_string(),
                202,
            )
            .await;
        assert_eq!(replay["data"]["operation_id"], op_id);
        // 同计划重复提交（无幂等键）冲突
        let again = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                SESSION,
                &json!({"digest": digest, "confirmed": true}).to_string(),
                409,
            )
            .await;
        assert_eq!(again["error"]["code"], "plan_already_applied");

        // 摘要不匹配、未确认均拒绝
        let plan2 = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "panel.monitor", "action": "disable"}).to_string(),
                200,
            )
            .await;
        let pid2 = plan2["data"]["plan_id"].as_str().unwrap();
        let dg2 = plan2["data"]["digest"].as_str().unwrap();
        let reused_key = app
            .request(
                "POST",
                &format!("/apps/plans/{pid2}/apply"),
                &format!("{SESSION}Idempotency-Key: k-enable-1\r\n"),
                &json!({"digest": dg2, "confirmed": true}).to_string(),
                409,
            )
            .await;
        assert_eq!(reused_key["error"]["code"], "idempotency_key_conflict");
        let bad = app
            .request(
                "POST",
                &format!("/apps/plans/{pid2}/apply"),
                SESSION,
                &json!({"digest": "deadbeef", "confirmed": true}).to_string(),
                409,
            )
            .await;
        assert_eq!(bad["error"]["code"], "plan_digest_mismatch");
        let unconfirmed = app
            .request(
                "POST",
                &format!("/apps/plans/{pid2}/apply"),
                SESSION,
                &json!({"digest": dg2, "confirmed": false}).to_string(),
                400,
            )
            .await;
        assert_eq!(unconfirmed["error"]["code"], "confirmation_required");
        let done = app
            .request(
                "POST",
                &format!("/apps/plans/{pid2}/apply"),
                SESSION,
                &json!({"digest": dg2, "confirmed": true}).to_string(),
                202,
            )
            .await;
        assert_eq!(done["data"]["status"], "succeeded");
        assert!(!app.state.modules.is_enabled("monitor"));
        assert!(!app.state.metrics.monitor_enabled());
        // 实时指标采集属于核心，停用 monitor 后仍继续运行且接口可用。
        assert!(app.state.supervisor.is_collector_running());
        app.get("/system/metrics", 200).await;
        assert_eq!(
            app.get("/system/metrics/history", 403).await["error"]["code"],
            "module_disabled"
        );
    }

    #[tokio::test]
    async fn apps_plan_reports_core_protection_and_profiles_apply() {
        let app = App::new_fresh().await;
        let core_plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "panel.auth", "action": "disable"}).to_string(),
                200,
            )
            .await;
        assert_eq!(core_plan["data"]["executable"], false);
        assert!(
            core_plan["data"]["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap().contains("核心"))
        );
        let pid = core_plan["data"]["plan_id"].as_str().unwrap();
        let digest = core_plan["data"]["digest"].as_str().unwrap();
        let rejected = app
            .request(
                "POST",
                &format!("/apps/plans/{pid}/apply"),
                SESSION,
                &json!({"digest": digest, "confirmed": true}).to_string(),
                422,
            )
            .await;
        assert_eq!(rejected["error"]["code"], "plan_not_executable");

        let profiles = app.get("/apps/profiles", 200).await;
        let items = profiles["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(profiles["data"]["profile_configured"], false);
        assert_eq!(items[0]["id"], "minimal");

        // 应用网站服务器预设
        let reset_minimal = app
            .request(
                "POST",
                "/apps/profiles/apply",
                SESSION,
                &json!({"profile_id": "minimal"}).to_string(),
                200,
            )
            .await;
        assert_eq!(reset_minimal["data"]["profile_id"], "minimal");
        let applied = app
            .request(
                "POST",
                "/apps/profiles/apply",
                SESSION,
                &json!({"profile_id": "basic_ops"}).to_string(),
                200,
            )
            .await;
        assert_eq!(applied["data"]["profile_id"], "basic_ops");
        assert!(app.state.modules.is_enabled("monitor"));
        assert!(app.state.metrics.monitor_enabled());
        // 系统运维与文件管理已转为核心，不受预设切换影响。
        assert!(app.state.modules.is_enabled("ops"));
        assert!(app.state.modules.is_enabled("files"));
        assert!(app.state.supervisor.is_collector_running());
        let after = app.get("/apps/profiles", 200).await;
        assert_eq!(after["data"]["applied_profile"], "basic_ops");
        assert_eq!(after["data"]["profile_configured"], true);

        // 切到极简模式：全部可选模块停用并释放监控采集
        let minimal = app
            .request(
                "POST",
                "/apps/profiles/apply",
                SESSION,
                &json!({"profile_id": "minimal"}).to_string(),
                200,
            )
            .await;
        assert_eq!(minimal["data"]["profile_id"], "minimal");
        assert!(!app.state.modules.is_enabled("monitor"));
        assert!(!app.state.metrics.monitor_enabled());
        assert!(app.state.modules.is_enabled("ops"));
        assert!(app.state.modules.is_enabled("files"));
        // 极简模式只停历史与告警，实时采集仍持续运行。
        assert!(app.state.supervisor.is_collector_running());
        app.get("/system/metrics", 200).await;
        assert_eq!(
            app.get("/system/metrics/history", 403).await["error"]["code"],
            "module_disabled"
        );
        assert!(!app.state.modules.is_enabled("agents"));

        // 自定义非法模块被拒绝
        let bad = app
            .request(
                "POST",
                "/apps/profiles/apply",
                SESSION,
                &json!({"profile_id": "custom", "modules": ["overview"]}).to_string(),
                400,
            )
            .await;
        assert_eq!(bad["error"]["code"], "invalid_profile_module");
    }

    #[tokio::test]
    async fn apps_capabilities_and_detail_views() {
        let app = App::new_fresh().await;
        let caps = app.get("/apps/capabilities", 200).await;
        let list = caps["data"]["capabilities"].as_array().unwrap();
        assert!(list.iter().any(|c| c["id"] == "cap.docker.api"));
        assert!(list.iter().any(|c| c["id"] == "cap.systemd"));
        let refreshed = app.post("/apps/refresh", 200).await;
        assert!(refreshed["data"]["checked_at"].as_i64().unwrap() > 0);

        let detail = app.get("/apps/panel.docker", 200).await;
        assert_eq!(detail["data"]["app"]["id"], "panel.docker");
        assert_eq!(detail["data"]["app"]["ownership"], "builtin");
        assert!(detail["data"]["app"]["available_actions"].is_array());
        assert!(detail["data"]["instances"].is_array());
        let cfg = &detail["data"]["initial_config"];
        assert_eq!(cfg["driver"], "builtin");
        assert!(!cfg["entries"].as_array().unwrap().is_empty());
        assert!(cfg["config_json"].is_object());
        let missing = app.get("/apps/panel.missing", 404).await;
        assert_eq!(missing["error"]["code"], "app_not_found");

        let instances = app.get("/apps/instances", 200).await;
        assert!(instances["data"]["items"].is_array());
    }

    #[tokio::test]
    async fn apps_system_catalog_plans_and_service_actions_validate() {
        let app = App::new_fresh().await;
        let list = app.get("/apps", 200).await;
        let items = list["data"]["items"].as_array().unwrap();
        let nginx = items
            .iter()
            .find(|a| a["id"] == "sys.nginx")
            .expect("sys.nginx listed");
        assert_eq!(nginx["variants"][0]["driver"], "apt");
        assert_eq!(nginx["variants"][0]["delivery"]["driver"], "apt");
        let nginx_detail = app.get("/apps/sys.nginx", 200).await;
        let apt_instance = nginx_detail["data"]["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|instance| instance["driver"] == "apt");
        let installed = apt_instance.is_some();
        let actions = nginx["available_actions"].as_array().unwrap();
        if let Some(instance) = apt_instance {
            assert_eq!(instance["ownership"], "external");
            assert!(!actions.contains(&json!("uninstall")));
        } else {
            assert!(actions.contains(&json!("install")));
        }

        // 详情接口返回 apt 依赖能力与实例状态
        let detail = app.get("/apps/sys.redis", 200).await;
        assert_eq!(detail["data"]["app"]["name"], "Redis");
        assert_eq!(detail["data"]["app"]["variants"][0]["driver"], "apt");
        let cfg = &detail["data"]["initial_config"];
        assert_eq!(cfg["driver"], "apt");
        assert!(
            cfg["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["label"] == "软件包")
        );
        assert!(cfg["config_json"]["package"].is_string());
        assert!(cfg["config_json"]["docker"].is_object());
        assert!(
            detail["data"]["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "cap.apt")
        );
        let missing = app.get("/apps/sys.missing", 404).await;
        assert_eq!(missing["error"]["code"], "app_not_found");

        // 不支持的 action 与错误 variant 校验
        let unsupported = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "sys.nginx", "action": "enable"}).to_string(),
                422,
            )
            .await;
        assert_eq!(unsupported["error"]["code"], "unsupported_action");
        let bad_variant = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "sys.nginx", "variant_id": "docker", "action": "install"})
                    .to_string(),
                422,
            )
            .await;
        assert_eq!(bad_variant["error"]["code"], "unsupported_variant");

        // 生成一个与当前状态相反的系统安装/卸载计划（不实际执行）
        let action = if installed { "uninstall" } else { "install" };
        let plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "sys.nginx", "action": action}).to_string(),
                200,
            )
            .await;
        let data = &plan["data"];
        assert_eq!(data["driver"], "apt");
        assert_eq!(data["app_id"], "sys.nginx");
        assert_eq!(data["action"], action);
        assert!(data["steps"].as_array().unwrap().len() >= 3);
        assert!(data["digest"].as_str().unwrap().len() == 64);
        let plan_id = data["plan_id"].as_str().unwrap();
        let saved = app.get(&format!("/apps/plans/{plan_id}"), 200).await;
        assert_eq!(saved["data"]["plan_id"], plan_id);
        assert_eq!(saved["data"]["driver"], "apt");

        // 摘要不匹配拒绝；未确认拒绝
        let bad_digest = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                SESSION,
                &json!({"digest": "deadbeef", "confirmed": true}).to_string(),
                409,
            )
            .await;
        assert_eq!(bad_digest["error"]["code"], "plan_digest_mismatch");
        let digest = data["digest"].as_str().unwrap();
        let (status, code) = if data["executable"] == true {
            (400, "confirmation_required")
        } else {
            (422, "plan_not_executable")
        };
        let unconfirmed = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                SESSION,
                &json!({"digest": digest, "confirmed": false}).to_string(),
                status,
            )
            .await;
        assert_eq!(unconfirmed["error"]["code"], code);
    }

    #[tokio::test]
    async fn apps_docker_catalog_dual_variants_and_plans_validate() {
        let app = App::new_fresh().await;
        let list = app.get("/apps?include_core=true", 200).await;
        let items = list["data"]["items"].as_array().unwrap();

        // 纯 Docker 应用：docker.* 命名空间，driver=docker
        let kuma = items
            .iter()
            .find(|a| a["id"] == "docker.uptime-kuma")
            .expect("docker.uptime-kuma listed");
        assert_eq!(kuma["variants"][0]["driver"], "docker");
        assert_eq!(kuma["variants"][0]["delivery"]["driver"], "docker");
        let actions: Vec<&str> = kuma["available_actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        if kuma["enabled"] == true {
            // 新数据库不会接管宿主上已有的容器。
            assert_eq!(kuma["ownership"], "external");
            assert!(!actions.contains(&"remove"));
        } else {
            assert_eq!(kuma["version"], "");
            assert!(actions.contains(&"deploy"));
        }
        let versions = kuma["variants"][0]["versions"].as_array().unwrap();
        assert!(versions.iter().any(|tag| tag == "1.23.16"));
        assert_eq!(
            &kuma["available_versions"],
            &kuma["variants"][0]["versions"]
        );
        assert!(kuma["update_versions"].as_array().unwrap().is_empty());
        assert!(
            kuma["changelog_url"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );
        // 指定版本部署计划：步骤使用所选版本
        let versioned = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.uptime-kuma", "variant_id": "docker", "action": "deploy", "parameters": {"version": " 1.23.16 "}})
                    .to_string(),
                200,
            )
            .await;
        assert_eq!(versioned["data"]["parameters"]["version"], "1.23.16");
        assert!(
            versioned["data"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s.as_str().unwrap().contains("louislam/uptime-kuma:1.23.16"))
        );
        let id = versioned["data"]["plan_id"].as_str().unwrap();
        let saved = app.get(&format!("/apps/plans/{id}"), 200).await;
        for field in ["driver", "variant_id", "parameters", "steps", "digest"] {
            assert_eq!(saved["data"][field], versioned["data"][field], "{field}");
        }
        let default_plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.uptime-kuma", "action": "deploy"}).to_string(),
                200,
            )
            .await;
        assert_eq!(default_plan["data"]["parameters"]["version"], versions[0]);
        assert_ne!(default_plan["data"]["digest"], versioned["data"]["digest"]);

        for version in [json!("evil"), json!(123), json!(null), json!(" ")] {
            let bad_version = app
                .request(
                    "POST",
                    "/apps/plans",
                    SESSION,
                    &json!({"app_id": "docker.uptime-kuma", "action": "deploy", "parameters": {"version": version}})
                        .to_string(),
                    200,
                )
                .await;
            assert_eq!(bad_version["data"]["executable"], false);
            assert!(
                bad_version["data"]["conflicts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|conflict| conflict.as_str().unwrap().contains("受控镜像版本"))
            );
        }
        let update = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.uptime-kuma", "action": "update"}).to_string(),
                200,
            )
            .await;
        assert_eq!(update["data"]["action"], "update");
        assert_eq!(update["data"]["executable"], false);
        assert_eq!(update["data"]["steps"].as_array().unwrap().len(), 4);
        assert!(!update["data"]["conflicts"].as_array().unwrap().is_empty());

        // 双模应用：sys.nginx 同时拥有 apt 与 docker 两个部署方案
        let nginx = items.iter().find(|a| a["id"] == "sys.nginx").unwrap();
        let variants = nginx["variants"].as_array().unwrap();
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0]["driver"], "apt");
        assert_eq!(variants[1]["driver"], "docker");
        assert_eq!(variants[1]["delivery"]["template_id"], "nginx");
        assert!(!variants[1]["versions"].as_array().unwrap().is_empty());
        assert!(!nginx["available_versions"].as_array().unwrap().is_empty());
        assert!(
            nginx["changelog_url"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );

        assert!(variants[0]["versions"].is_array());
        assert!(nginx["update_versions"].as_array().unwrap().is_empty());
        for (variant, driver) in [
            (Some("docker"), "docker"),
            (Some("apt"), "apt"),
            (None, "apt"),
        ] {
            let mut body = json!({"app_id": "sys.nginx", "action": "update"});
            if let Some(variant) = variant {
                body["variant_id"] = json!(variant);
            }
            let plan = app
                .request("POST", "/apps/plans", SESSION, &body.to_string(), 200)
                .await;
            let data = &plan["data"];
            assert_eq!(data["driver"], driver);
            assert_eq!(data["variant_id"], driver);
            assert_eq!(data["steps"].as_array().unwrap().len(), 4);
            assert_eq!(data["executable"], false);
            assert!(!data["conflicts"].as_array().unwrap().is_empty());
            let id = data["plan_id"].as_str().unwrap();
            let saved = app.get(&format!("/apps/plans/{id}"), 200).await;
            assert_eq!(saved["data"]["driver"], driver);
            assert_eq!(saved["data"]["variant_id"], driver);
            assert_eq!(saved["data"]["parameters"], data["parameters"]);
        }

        // 目录和详情的摘要一致，健康探测的时间戳除外。
        let detail = app.get("/apps/docker.uptime-kuma", 200).await;
        let nginx_detail = app.get("/apps/sys.nginx", 200).await;
        for (listed, detailed) in [(kuma, &detail), (nginx, &nginx_detail)] {
            let mut listed = listed.clone();
            let mut detailed = detailed["data"]["app"].clone();
            listed["health"]
                .as_object_mut()
                .unwrap()
                .remove("checked_at");
            detailed["health"]
                .as_object_mut()
                .unwrap()
                .remove("checked_at");
            assert_eq!(listed, detailed);
        }
        assert_eq!(detail["data"]["app"]["name"], "Uptime Kuma");
        assert_eq!(detail["data"]["app"]["variants"][0]["driver"], "docker");
        let cfg = &detail["data"]["initial_config"];
        assert_eq!(cfg["driver"], "docker");
        assert!(
            cfg["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["label"] == "镜像")
        );
        assert!(cfg["config_json"]["image"].is_string());
        assert!(cfg["config_json"]["ports"].is_array());
        assert!(
            detail["data"]["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "cap.docker.api")
        );
        let missing = app.get("/apps/docker.missing", 404).await;
        assert_eq!(missing["error"]["code"], "app_not_found");

        // 不支持的 action 被拒绝
        let bad = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.uptime-kuma", "action": "enable"}).to_string(),
                422,
            )
            .await;
        assert_eq!(bad["error"]["code"], "unsupported_action");

        // 生成纯 Docker 应用的部署或移除计划（不实际执行，避免拉取镜像）
        let deployed = kuma["enabled"].as_bool().unwrap();
        let action = if deployed { "remove" } else { "deploy" };
        let plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.uptime-kuma", "action": action}).to_string(),
                200,
            )
            .await;
        let data = &plan["data"];
        assert_eq!(data["driver"], "docker");
        assert_eq!(data["variant_id"], "docker");
        assert_eq!(data["action"], action);
        assert!(data["steps"].as_array().unwrap().len() >= 3);
        assert_eq!(data["digest"].as_str().unwrap().len(), 64);

        // 双模应用在未指定 variant 时，部署和移除都走 Docker 方案。
        for action in ["deploy", "remove"] {
            let plan = app
                .request(
                    "POST",
                    "/apps/plans",
                    SESSION,
                    &json!({"app_id": "sys.nginx", "action": action}).to_string(),
                    200,
                )
                .await;
            assert_eq!(plan["data"]["driver"], "docker");
            assert_eq!(plan["data"]["variant_id"], "docker");
            assert_eq!(plan["data"]["app_id"], "sys.nginx");
            assert!(
                plan["data"]["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s.as_str().unwrap().contains("compose"))
            );
        }
    }

    #[tokio::test]
    async fn apps_new_one_click_templates_validate_parameters_and_plans() {
        let app = App::new_fresh().await;
        let list = app.get("/apps?include_core=true", 200).await;
        let items = list["data"]["items"].as_array().unwrap();

        let new_templates = [
            ("docker.wordpress", "web", true),
            ("docker.halo", "web", true),
            ("docker.nginx-proxy-manager", "web", true),
            ("docker.mongodb", "database", true),
            ("docker.valkey", "database", true),
            ("docker.grafana", "monitor", false),
            ("docker.jenkins", "development", false),
            ("docker.registry", "development", true),
            ("docker.adminer", "database", false),
            ("docker.mailpit", "development", false),
        ];
        for (id, category, has_data_dir) in new_templates {
            let item = items
                .iter()
                .find(|app| app["id"] == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(item["category"], category, "{id}");
            let variant = &item["variants"][0];
            assert_eq!(variant["driver"], "docker", "{id}");
            assert!(!variant["versions"].as_array().unwrap().is_empty(), "{id}");
            assert!(
                !variant["requirements"].as_array().unwrap().is_empty(),
                "{id}"
            );
            let permissions = variant["permissions"].as_array().unwrap();
            assert!(permissions.contains(&json!("apps.manage")), "{id}");
            assert!(permissions.contains(&json!("docker.manage")), "{id}");
            let schema = variant["parameter_schema"].as_array().unwrap();
            for (key, kind) in [
                ("version", "select"),
                ("port", "port"),
                ("timezone", "select"),
            ] {
                assert!(
                    schema
                        .iter()
                        .any(|spec| spec["key"] == key && spec["kind"] == kind),
                    "{id} missing {key}/{kind}"
                );
            }
            if has_data_dir {
                assert!(
                    schema
                        .iter()
                        .any(|spec| spec["key"] == "data_dir" && spec["kind"] == "text"),
                    "{id} missing data_dir"
                );
            }
            assert!(!item["changelog_url"].as_str().unwrap().is_empty(), "{id}");
        }
        let mailpit = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id":"docker.mailpit", "action":"deploy", "variant_id":"docker",
                "parameters":{"port":"18025", "smtp_port":"2525"}})
                .to_string(),
                200,
            )
            .await;
        assert!(
            mailpit["data"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning
                    .as_str()
                    .unwrap()
                    .contains("127.0.0.1:18025, 127.0.0.1:2525"))
        );

        let wordpress = items
            .iter()
            .find(|app| app["id"] == "docker.wordpress")
            .unwrap();
        let schema = wordpress["variants"][0]["parameter_schema"]
            .as_array()
            .unwrap();
        assert!(schema.iter().any(|spec| spec["key"] == "domain"));
        assert!(
            schema
                .iter()
                .any(|spec| spec["key"] == "admin_user" && spec["kind"] == "text")
        );
        assert!(
            schema
                .iter()
                .any(|spec| spec["key"] == "admin_password" && spec["kind"] == "password")
        );
        assert!(items.iter().any(|app| app["id"] == "sys.memcached"));
        assert!(items.iter().any(|app| app["id"] == "sys.supervisor"));

        let plan = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({
                    "app_id": "docker.wordpress",
                    "variant_id": "docker",
                    "action": "deploy",
                    "parameters": {
                        "version": "6.8-php8.3-apache",
                        "port": "8099",
                        "domain": " Blog.Example.com ",
                        "admin_user": "wp_admin",
                        "admin_password": "Str0ng-pass!",
                        "data_dir": "./data/site",
                        "timezone": "Asia/Shanghai"
                    }
                })
                .to_string(),
                200,
            )
            .await;
        let data = &plan["data"];
        assert_eq!(data["driver"], "docker");
        assert_eq!(data["parameters"]["version"], "6.8-php8.3-apache");
        assert_eq!(data["parameters"]["port"], "8099");
        assert_eq!(data["parameters"]["domain"], "blog.example.com");
        assert_eq!(data["parameters"]["admin_user"], "wp_admin");
        assert_eq!(data["parameters"]["admin_password"], "***");
        assert_eq!(data["parameters"]["data_dir"], "./data/site");
        assert_eq!(data["parameters"]["timezone"], "Asia/Shanghai");
        assert!(data["steps"].as_array().unwrap().iter().any(|step| {
            step.as_str()
                .unwrap()
                .contains("wordpress:6.8-php8.3-apache")
        }));
        let plan_id = data["plan_id"].as_str().unwrap();
        let digest = data["digest"].as_str().unwrap();
        let saved = app.get(&format!("/apps/plans/{plan_id}"), 200).await;
        assert_eq!(saved["data"]["parameters"], data["parameters"]);
        // apply 请求体不允许夹带参数（参数只能随计划确认并校验）。
        let tampered = app
            .request(
                "POST",
                &format!("/apps/plans/{plan_id}/apply"),
                SESSION,
                &json!({
                    "digest": digest,
                    "confirmed": true,
                    "parameters": {"port": "9999"}
                })
                .to_string(),
                400,
            )
            .await;
        assert_eq!(tampered["error"]["code"], "bad_request");

        let bad_port = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({
                    "app_id": "docker.wordpress",
                    "action": "deploy",
                    "parameters": {"port": "22"}
                })
                .to_string(),
                200,
            )
            .await;
        assert_eq!(bad_port["data"]["executable"], false);
        assert!(
            bad_port["data"]["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|conflict| conflict.as_str().unwrap().contains("1024-65535"))
        );

        for key in ["image", "command", "volumes", "privileged"] {
            let mut parameters = serde_json::Map::new();
            parameters.insert(key.to_string(), json!("evil"));
            let rejected = app
                .request(
                    "POST",
                    "/apps/plans",
                    SESSION,
                    &json!({
                        "app_id": "docker.wordpress",
                        "action": "deploy",
                        "parameters": parameters
                    })
                    .to_string(),
                    422,
                )
                .await;
            assert_eq!(rejected["error"]["code"], "dangerous_parameter", "{key}");
        }
        for parameters in [
            json!({"domain": "evil.com; rm -rf /"}),
            json!({"data_dir": "./data/../etc"}),
            json!({"admin_user": "root$(id)"}),
            json!({"admin_password": "abc$defgh"}),
        ] {
            let rejected = app
                .request(
                    "POST",
                    "/apps/plans",
                    SESSION,
                    &json!({
                        "app_id": "docker.wordpress",
                        "action": "deploy",
                        "parameters": parameters
                    })
                    .to_string(),
                    422,
                )
                .await;
            assert_eq!(rejected["error"]["code"], "dangerous_parameter");
        }
        let unknown = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({
                    "app_id": "docker.wordpress",
                    "action": "deploy",
                    "parameters": {"unknown": "x"}
                })
                .to_string(),
                422,
            )
            .await;
        assert_eq!(unknown["error"]["code"], "invalid_parameters");
        let apt_params = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({
                    "app_id": "sys.memcached",
                    "action": "install",
                    "parameters": {"port": "11211"}
                })
                .to_string(),
                422,
            )
            .await;
        assert_eq!(apt_params["error"]["code"], "invalid_parameters");

        // 升级与卸载计划均可生成并携带受控步骤。
        let update = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.wordpress", "action": "update"}).to_string(),
                200,
            )
            .await;
        assert_eq!(update["data"]["action"], "update");
        assert_eq!(update["data"]["steps"].as_array().unwrap().len(), 4);
        assert_eq!(update["data"]["parameters"]["version"], "6.9-php8.3-apache");
        let remove = app
            .request(
                "POST",
                "/apps/plans",
                SESSION,
                &json!({"app_id": "docker.wordpress", "action": "remove"}).to_string(),
                200,
            )
            .await;
        assert_eq!(remove["data"]["action"], "remove");
        assert_eq!(remove["data"]["steps"].as_array().unwrap().len(), 3);
    }

    const OP_SESSION: &str = "Cookie: zaook_session=opsess\r\nX-CSRF-Token: csrf\r\n";
    const VIEW_SESSION: &str = "Cookie: zaook_session=viewsess\r\nX-CSRF-Token: csrf\r\n";
    const TOTP_SESSION: &str = "Cookie: zaook_session=totpsess\r\nX-CSRF-Token: csrf\r\n";

    async fn add_user_session(app: &App, username: &str, role: &str, token: &str) -> i64 {
        let now = crate::auth::now_unix();
        let uid = app
            .state
            .db
            .create_user_with_role(username.into(), "!".into(), role, now)
            .await
            .unwrap();
        app.state
            .db
            .create_session(
                uid,
                crate::auth::sha256_hex(token),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
        uid
    }

    #[tokio::test]
    async fn panel_access_guards_login_assets_ws_and_rotates_tickets() {
        let app = App::new_fresh().await;
        let path = "/settings/access";
        add_user_session(&app, "view1", "viewer", "viewsess").await;
        for method in ["GET", "PUT"] {
            app.request(method, path, VIEW_SESSION, "{}", 403).await;
        }
        app.request("PUT", path, "Cookie: zaook_session=session\r\n", "{}", 403)
            .await;
        let spoofed = format!("{SESSION}X-Real-IP: 192.0.2.1\r\nX-Forwarded-For: 192.0.2.1\r\n");
        let view = app.request("GET", path, &spoofed, "", 200).await;
        assert_eq!(view["data"]["client_ip"], "127.0.0.1");
        assert_eq!(view["data"]["entry_enabled"], false);
        let locked = r#"{"entry":"/first-123","allowlist":["192.0.2.0/24"],"confirm":true}"#;
        assert_eq!(
            app.request("PUT", path, &spoofed, locked, 400).await["error"]["code"],
            "lockout_guard"
        );
        for body in [
            r#"{"entry":"/api/v1/login","allowlist":[],"confirm":true}"#,
            r#"{"entry":"/first-123","allowlist":[],"confirm":false}"#,
            r#"{"allowlist":["127.0.0.1/24"],"confirm":true}"#,
            r#"{"allowlist":["::/0","127.0.0.1"],"confirm":true}"#,
        ] {
            app.request("PUT", path, SESSION, body, 400).await;
        }
        let body =
            r#"{"entry":"/first-123","allowlist":["127.0.0.0/8","2001:db8::/64"],"confirm":true}"#;
        let view = app.request("PUT", path, SESSION, body, 200).await;
        assert_eq!(view["data"]["entry_enabled"], true);
        assert!(!view.to_string().contains("first-123"));
        app.get("/health", 200).await;
        for path in [
            "/",
            "/index.html",
            "/first-123/",
            "/api/v1/auth/status",
            "/api/v1/ws/terminal",
        ] {
            let (head, _) = app.exchange("GET", path, SESSION, "", 404).await;
            assert!(head.contains("cache-control: no-store"));
        }
        app.exchange("POST", "/api/v1/auth/login", "", "{}", 404)
            .await;
        let (head, _) = app.exchange("GET", "/first-123", "", "", 303).await;
        assert!(
            head.contains("location: /")
                && head.contains("HttpOnly")
                && head.contains("SameSite=Lax")
        );
        let ticket = head
            .lines()
            .find_map(|s| s.strip_prefix("set-cookie: "))
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        app.request("GET", path, &format!("Cookie: {ticket}\r\n"), "", 401)
            .await;
        let headers = format!("{SESSION}Cookie: {ticket}\r\n");
        app.request(
            "PUT",
            path,
            &headers,
            r#"{"allowlist":[],"confirm":true}"#,
            200,
        )
        .await;
        app.request(
            "PUT",
            path,
            &headers,
            r#"{"entry":"/second-456","allowlist":[],"confirm":true}"#,
            200,
        )
        .await;
        app.exchange("GET", "/api/v1/auth/status", &headers, "", 404)
            .await;
        app.exchange("GET", "/first-123", "", "", 404).await;
        app.exchange("GET", "/second-456", "", "", 303).await;
        let (rows, _) = app
            .state
            .db
            .list_audit(1, 20, Some("settings.access".into()))
            .await
            .unwrap();
        assert!(rows.iter().any(|row| row.result == "failure"));
        assert!(rows.iter().any(|row| row.result == "success"));
        assert!(
            rows.iter()
                .all(|row| !row.detail.contains("first-123") && !row.detail.contains("second-456"))
        );
    }

    #[tokio::test]
    async fn panel_access_requires_one_trusted_ip_and_checks_it_before_entry() {
        let app = App::with_proxies(vec!["127.0.0.1".parse().unwrap()]).await;
        let headers = format!("{SESSION}X-Real-IP: 2001:db8::1\r\n");
        let body = r#"{"entry":"/safe-entry","allowlist":["2001:db8::/64"],"confirm":true}"#;
        app.request("PUT", "/settings/access", &headers, body, 200)
            .await;
        for headers in [
            "",
            "X-Real-IP: 2001:db8::1\r\nX-Real-IP: ::1\r\n",
            "X-Real-IP: 2001:db8::1, ::1\r\n",
            "X-Real-IP: 2001:db8:0:1::1\r\nX-Forwarded-For: 2001:db8::1\r\n",
        ] {
            for target in ["/safe-entry", "/api/v1/health", "/api/v1/ws/terminal"] {
                app.exchange("GET", target, headers, "", 403).await;
            }
        }
        app.exchange(
            "GET",
            "/safe-entry",
            "X-Real-IP: 2001:db8::ffff\r\n",
            "",
            303,
        )
        .await;
    }

    #[tokio::test]
    async fn rbac_restricts_operator_and_viewer_routes() {
        let app = App::new().await;
        add_user_session(&app, "op1", "operator", "opsess").await;
        add_user_session(&app, "view1", "viewer", "viewsess").await;

        // 管理员：用户管理可访问。
        app.get("/users", 200).await;

        // 运维：可读写文件与查看审计，但不能管理用户/设置/模块。
        app.request("GET", "/system/info", OP_SESSION, "", 200)
            .await;
        app.request("GET", "/audit/logs", OP_SESSION, "", 200).await;
        let denied = app.request("GET", "/users", OP_SESSION, "", 403).await;
        assert_eq!(denied["error"]["code"], "forbidden");
        let denied = app
            .request("POST", "/modules/monitor/disable", OP_SESSION, "", 403)
            .await;
        assert_eq!(denied["error"]["code"], "forbidden");
        let denied = app
            .request("POST", "/apps/plugins/sample", OP_SESSION, "", 403)
            .await;
        assert_eq!(denied["error"]["code"], "forbidden");
        // 运维可调整界面主题并写入文件。
        app.request(
            "PUT",
            "/settings",
            OP_SESSION,
            r#"{"ui.theme":"dark"}"#,
            200,
        )
        .await;
        let target = format!("/tmp/zaook-rbac-op-{}", crate::auth::random_hex(4));
        app.request(
            "POST",
            "/files/mkdir",
            OP_SESSION,
            &json!({ "path": target }).to_string(),
            200,
        )
        .await;
        let _ = std::fs::remove_dir(&target);

        // 只读：可读系统信息与文件列表，写入类接口统一 403。
        app.request("GET", "/system/info", VIEW_SESSION, "", 200)
            .await;
        app.request("GET", "/files/list?path=/tmp", VIEW_SESSION, "", 200)
            .await;
        let denied = app
            .request("GET", "/audit/logs", VIEW_SESSION, "", 403)
            .await;
        assert_eq!(denied["error"]["code"], "forbidden");
        let forbidden_path = format!("/tmp/zaook-rbac-view-{}", crate::auth::random_hex(4));
        let denied = app
            .request(
                "POST",
                "/files/mkdir",
                VIEW_SESSION,
                &json!({ "path": forbidden_path }).to_string(),
                403,
            )
            .await;
        assert_eq!(denied["error"]["code"], "forbidden");
        assert!(!Path::new(&forbidden_path).exists());
        let denied = app
            .request("POST", "/terminal/sessions", VIEW_SESSION, "{}", 403)
            .await;
        assert_eq!(denied["error"]["code"], "forbidden");
    }

    #[tokio::test]
    async fn admin_manages_users_and_totp_login_flow() {
        let app = App::new_fresh().await;

        // 创建用户与校验。
        let created = app
            .request(
                "POST",
                "/users",
                SESSION,
                &json!({"username":"viewer1","password":"passw0rd!","role":"viewer"}).to_string(),
                200,
            )
            .await;
        assert_eq!(created["data"]["ok"], true);
        let dup = app
            .request(
                "POST",
                "/users",
                SESSION,
                &json!({"username":"viewer1","password":"passw0rd!","role":"viewer"}).to_string(),
                409,
            )
            .await;
        assert_eq!(dup["error"]["code"], "username_exists");
        let bad_role = app
            .request(
                "POST",
                "/users",
                SESSION,
                &json!({"username":"bad1","password":"passw0rd!","role":"root"}).to_string(),
                400,
            )
            .await;
        assert_eq!(bad_role["error"]["code"], "invalid_role");

        let list = app.get("/users", 200).await;
        let items = list["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let admin_id = items.iter().find(|u| u["current"] == true).unwrap()["id"]
            .as_i64()
            .unwrap();
        let viewer_id = items.iter().find(|u| u["username"] == "viewer1").unwrap()["id"]
            .as_i64()
            .unwrap();
        assert_eq!(
            items.iter().find(|u| u["username"] == "viewer1").unwrap()["role"],
            "viewer"
        );

        // 角色调整、重置密码、删除与越权保护。
        app.request(
            "PUT",
            &format!("/users/{viewer_id}"),
            SESSION,
            &json!({"role":"operator"}).to_string(),
            200,
        )
        .await;
        app.request(
            "PUT",
            &format!("/users/{admin_id}"),
            SESSION,
            &json!({"role":"viewer"}).to_string(),
            400,
        )
        .await;
        app.request(
            "POST",
            &format!("/users/{viewer_id}/password"),
            SESSION,
            &json!({"new_password":"newpassw0rd!"}).to_string(),
            200,
        )
        .await;
        let del_self = app
            .request("DELETE", &format!("/users/{admin_id}"), SESSION, "", 400)
            .await;
        assert_eq!(del_self["error"]["code"], "cannot_delete_self");
        app.request("DELETE", &format!("/users/{viewer_id}"), SESSION, "", 200)
            .await;
        let missing = app
            .request(
                "PUT",
                &format!("/users/{viewer_id}"),
                SESSION,
                &json!({"role":"viewer"}).to_string(),
                404,
            )
            .await;
        assert_eq!(missing["error"]["code"], "user_not_found");

        // TOTP：新用户开启两步验证后，登录必须携带有效动态码。
        let now = crate::auth::now_unix();
        let hash = crate::auth::hash_password("passw0rd!").unwrap();
        let uid = app
            .state
            .db
            .create_user_with_role("totpadmin".into(), hash, "admin", now)
            .await
            .unwrap();
        app.state
            .db
            .create_session(
                uid,
                crate::auth::sha256_hex("totpsess"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
        let setup = app
            .request("POST", "/auth/totp/setup", TOTP_SESSION, "", 200)
            .await;
        let secret = setup["data"]["secret"].as_str().unwrap().to_string();
        assert_eq!(secret.len(), 32);
        assert!(
            setup["data"]["otpauth_url"]
                .as_str()
                .unwrap()
                .starts_with("otpauth://totp/")
        );
        let bad = app
            .request(
                "POST",
                "/auth/totp/enable",
                TOTP_SESSION,
                &json!({"code":"bad"}).to_string(),
                400,
            )
            .await;
        assert_eq!(bad["error"]["code"], "invalid_totp");
        let key = crate::auth::base32_decode(&secret).unwrap();
        let code_for = |ts: i64| format!("{:06}", crate::auth::hotp(&key, (ts / 30) as u64));
        let code = code_for(crate::auth::now_unix());
        app.request(
            "POST",
            "/auth/totp/enable",
            TOTP_SESSION,
            &json!({"code": code}).to_string(),
            200,
        )
        .await;
        let status = app
            .request("GET", "/auth/status", TOTP_SESSION, "", 200)
            .await;
        assert_eq!(status["data"]["totp_enabled"], true);
        assert_eq!(status["data"]["role"], "admin");

        let login_body = json!({"username":"totpadmin","password":"passw0rd!"});
        let need = app
            .request("POST", "/auth/login", "", &login_body.to_string(), 401)
            .await;
        assert_eq!(need["error"]["code"], "totp_required");
        let wrong_body = json!({"username":"totpadmin","password":"passw0rd!","totp_code": if code == "000000" { "111111" } else { "000000" }});
        let wrong = app
            .request("POST", "/auth/login", "", &wrong_body.to_string(), 401)
            .await;
        assert_eq!(wrong["error"]["code"], "invalid_totp");
        let ok_body = json!({"username":"totpadmin","password":"passw0rd!","totp_code": code_for(crate::auth::now_unix())});
        let ok = app
            .request("POST", "/auth/login", "", &ok_body.to_string(), 200)
            .await;
        assert_eq!(ok["data"]["username"], "totpadmin");
        assert!(ok["data"]["token"].as_str().unwrap().len() == 64);

        // 关闭 TOTP：密码错误拒绝，正确后恢复普通登录。
        let wrong_pw = app
            .request(
                "POST",
                "/auth/totp/disable",
                TOTP_SESSION,
                &json!({"password":"nope"}).to_string(),
                400,
            )
            .await;
        assert_eq!(wrong_pw["error"]["code"], "current_password_wrong");
        app.request(
            "POST",
            "/auth/totp/disable",
            TOTP_SESSION,
            &json!({"password":"passw0rd!"}).to_string(),
            200,
        )
        .await;
        app.request("POST", "/auth/login", "", &login_body.to_string(), 200)
            .await;
    }
}
