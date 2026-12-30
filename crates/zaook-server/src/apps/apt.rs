//! V2 系统软件市场：受控 APT 配方、宿主探测与命令执行（仅固定配方，不接受任意包名/Shell）。

use std::{
    collections::HashMap, env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command,
};

use serde::Serialize;

use crate::apps::model::{
    AppDescriptor, AppVariant, Cardinality, Delivery, DriverKind, Requirement,
    ResourceRequirements, RiskLevel,
};

#[derive(Debug, Clone, Copy)]
pub struct Recipe {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub tags: &'static [&'static str],
    /// 受控包名，仅来自静态配方，禁止外部输入。
    pub package: &'static str,
    pub service: Option<&'static str>,
    pub ports: &'static [u16],
    pub risk: RiskLevel,
    pub min_memory_mb: u32,
    pub min_disk_mb: u32,
}

const RECIPES: &[Recipe] = &[
    Recipe {
        id: "memcached",
        name: "Memcached",
        description: "分布式内存缓存服务，使用发行版的 memcached 配置与 systemd 单元",
        category: "database",
        tags: &["内存缓存", "分布式缓存", "键值", "cache", "kv"],
        package: "memcached",
        service: Some("memcached"),
        ports: &[11211],
        risk: RiskLevel::Medium,
        min_memory_mb: 96,
        min_disk_mb: 20,
    },
    Recipe {
        id: "supervisor",
        name: "Supervisor",
        description: "管理后台进程，支持自动启动、故障重启与日志轮转",
        category: "system",
        tags: &["进程守护", "进程管理", "自动重启", "supervisord"],
        package: "supervisor",
        service: Some("supervisor"),
        ports: &[],
        risk: RiskLevel::High,
        min_memory_mb: 64,
        min_disk_mb: 60,
    },
    Recipe {
        id: "nginx",
        name: "Nginx",
        description: "高性能 Web 服务器与反向代理（系统安装，systemd 服务 nginx）",
        category: "web",
        tags: &[
            "web",
            "网站",
            "反代",
            "reverse proxy",
            "负载均衡",
            "静态托管",
        ],
        package: "nginx",
        service: Some("nginx"),
        ports: &[80, 443],
        risk: RiskLevel::High,
        min_memory_mb: 32,
        min_disk_mb: 30,
    },
    Recipe {
        id: "caddy",
        name: "Caddy",
        description: "自动 HTTPS 的现代 Web 服务器与反向代理（系统安装，systemd 服务 caddy）",
        category: "web",
        tags: &[
            "web",
            "网站",
            "反代",
            "reverse proxy",
            "自动证书",
            "静态托管",
        ],
        package: "caddy",
        service: Some("caddy"),
        ports: &[80, 443],
        risk: RiskLevel::High,
        min_memory_mb: 64,
        min_disk_mb: 80,
    },
    Recipe {
        id: "redis",
        name: "Redis",
        description: "内存键值数据库与缓存（系统安装，systemd 服务 redis-server）",
        category: "database",
        tags: &["缓存", "键值", "内存数据库", "cache", "kv", "nosql"],
        package: "redis-server",
        service: Some("redis-server"),
        ports: &[6379],
        risk: RiskLevel::Medium,
        min_memory_mb: 64,
        min_disk_mb: 40,
    },
    Recipe {
        id: "mariadb",
        name: "MariaDB",
        description: "MySQL 兼容关系数据库（系统安装，systemd 服务 mariadb）",
        category: "database",
        tags: &["mysql", "关系型数据库", "sql"],
        package: "mariadb-server",
        service: Some("mariadb"),
        ports: &[3306],
        risk: RiskLevel::High,
        min_memory_mb: 512,
        min_disk_mb: 500,
    },
    Recipe {
        id: "postgresql",
        name: "PostgreSQL",
        description: "对象关系数据库（系统安装，systemd 服务 postgresql）",
        category: "database",
        tags: &["pg", "postgres", "psql", "关系型数据库", "sql"],
        package: "postgresql",
        service: Some("postgresql"),
        ports: &[5432],
        risk: RiskLevel::High,
        min_memory_mb: 512,
        min_disk_mb: 500,
    },
    Recipe {
        id: "fail2ban",
        name: "Fail2ban",
        description: "SSH 暴力破解防护与自动封禁（系统安装，systemd 服务 fail2ban）",
        category: "security",
        tags: &["ssh", "防爆破", "IP 封禁", "入侵防护"],
        package: "fail2ban",
        service: Some("fail2ban"),
        ports: &[],
        risk: RiskLevel::High,
        min_memory_mb: 64,
        min_disk_mb: 40,
    },
    Recipe {
        id: "docker-engine",
        name: "Docker Engine",
        description: "容器运行时引擎（系统安装 docker.io，后续 Docker 应用依赖）",
        category: "container",
        tags: &["docker", "容器引擎", "镜像", "docker.io"],
        package: "docker.io",
        service: Some("docker"),
        ports: &[],
        risk: RiskLevel::Critical,
        min_memory_mb: 256,
        min_disk_mb: 600,
    },
    Recipe {
        id: "vsftpd",
        name: "vsftpd",
        description: "轻量 FTP 服务器（系统安装 vsftpd，systemd 服务 vsftpd）",
        category: "storage",
        tags: &["ftp", "ftps", "文件传输", "文件服务器"],
        package: "vsftpd",
        service: Some("vsftpd"),
        ports: &[21],
        risk: RiskLevel::High,
        min_memory_mb: 32,
        min_disk_mb: 20,
    },
];

pub fn recipes() -> &'static [Recipe] {
    RECIPES
}

pub fn find_recipe(id: &str) -> Option<&'static Recipe> {
    RECIPES.iter().find(|r| r.id == id)
}

pub fn app_id(recipe: &Recipe) -> String {
    format!("sys.{}", recipe.id)
}

pub fn instance_id(recipe: &Recipe) -> String {
    format!("sys:{}:default", recipe.id)
}

pub fn recipe_from_app_id(app_id: &str) -> Option<&'static Recipe> {
    app_id.strip_prefix("sys.").and_then(find_recipe)
}

pub fn descriptor(recipe: &Recipe) -> AppDescriptor {
    let mut tags = Vec::with_capacity(recipe.tags.len() + 3);
    tags.push("system".to_string());
    tags.push("apt".to_string());
    tags.extend(recipe.tags.iter().map(|tag| tag.to_string()));
    let mut variants = vec![AppVariant {
        id: "apt".to_string(),
        driver: DriverKind::Apt,
        delivery: Delivery::Apt {
            recipe_id: recipe.id.to_string(),
        },
        supported_os: vec!["debian".to_string(), "ubuntu".to_string()],
        requirements: vec![
            Requirement::Capability {
                id: "cap.apt".to_string(),
            },
            Requirement::Capability {
                id: "cap.systemd".to_string(),
            },
        ],
        recommends: Vec::new(),
        conflicts: Vec::new(),
        provides: vec![format!("package.{}", recipe.package)],
        permissions: vec!["packages.manage".to_string(), "services.manage".to_string()],
        resources: ResourceRequirements {
            min_memory_mb: recipe.min_memory_mb,
            recommended_memory_mb: recipe.min_memory_mb,
            min_disk_mb: recipe.min_disk_mb,
        },
        cardinality: Cardinality::Singleton,
        versions: Vec::new(),
        parameter_schema: super::parameters::apt_schema(),
    }];
    if let Some(docker_recipe) = crate::apps::docker::find_recipe(recipe.id) {
        variants.push(crate::apps::docker::docker_variant(docker_recipe));
        if !tags.iter().any(|tag| tag == "docker") {
            tags.push("docker".to_string());
        }
    }
    AppDescriptor {
        id: app_id(recipe),
        module_id: None,
        name: recipe.name.to_string(),
        description: recipe.description.to_string(),
        category: recipe.category.to_string(),
        version: "apt".to_string(),
        core: false,
        risk: recipe.risk,
        tags,
        page_slugs: Vec::new(),
        route_prefixes: Vec::new(),
        variants,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProbeInfo {
    pub installed: bool,
    pub version: String,
    /// apt-cache 候选版本（可升级到的版本），未获取到时为空。
    pub candidate: String,
    pub service_active: bool,
}

/// 解析 `apt-cache policy <pkg>...` 输出，返回 包名 → (已安装版本, 候选版本)。
pub fn parse_apt_policy(raw: &str) -> HashMap<String, (String, String)> {
    let mut map = HashMap::<String, (String, String)>::new();
    let mut current = None;
    for line in raw.lines() {
        if !line.starts_with([' ', '\t']) {
            current = line
                .trim_end()
                .strip_suffix(':')
                .filter(|name| !name.is_empty());
            continue;
        }
        let Some(package) = current else { continue };
        let line = line.trim_start();
        let (installed, version) = if let Some(v) = line.strip_prefix("Installed:") {
            (true, v)
        } else if let Some(v) = line.strip_prefix("Candidate:") {
            (false, v)
        } else {
            continue;
        };
        let entry = map.entry(package.to_owned()).or_default();
        let slot = if installed {
            &mut entry.0
        } else {
            &mut entry.1
        };
        let version = version.trim();
        if version == "(none)" {
            slot.clear();
        } else {
            version.clone_into(slot);
        }
    }
    map
}

fn apt_cache_candidates(packages: &[&str]) -> HashMap<String, (String, String)> {
    let out = Command::new("apt-cache")
        .arg("policy")
        .args(packages)
        .env("LC_ALL", "C")
        .output();
    match out {
        Ok(out) if out.status.success() => parse_apt_policy(&String::from_utf8_lossy(&out.stdout)),
        _ => HashMap::new(),
    }
}

/// 官方更新日志 / 发布说明地址。
pub fn changelog_url(recipe: &Recipe) -> &'static str {
    match recipe.id {
        "nginx" => "https://nginx.org/en/CHANGES",
        "caddy" => "https://github.com/caddyserver/caddy/releases",
        "redis" => "https://github.com/redis/redis/releases",
        "mariadb" => "https://mariadb.com/kb/en/mariadb-server-release-dates/",
        "postgresql" => "https://www.postgresql.org/docs/release/",
        "fail2ban" => "https://github.com/fail2ban/fail2ban/releases",
        "docker-engine" => "https://docs.docker.com/engine/release-notes/",
        "supervisor" => "https://github.com/Supervisor/supervisor/releases",
        "memcached" => "https://github.com/memcached/memcached/wiki/ReleaseNotes",
        _ => "",
    }
}

/// 更新命令序列：仅升级已安装软件包（保留现有配置），并尝试重启正在运行的服务。
pub fn update_commands(recipe: &Recipe) -> (CmdSpec, Option<CmdSpec>) {
    let upgrade = CmdSpec::new(
        "apt-get",
        &[
            "install",
            "--only-upgrade",
            "-y",
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
            recipe.package,
        ],
    );
    let restart = recipe
        .service
        .filter(|_| systemd_available())
        .map(|unit| CmdSpec::new("systemctl", &["try-restart", unit]));
    (upgrade, restart)
}

pub fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '+' | '.'))
}

/// 解析 `dpkg-query -W -f='${Package}\t${Status}\t${Version}\n'` 输出。
pub fn parse_dpkg_output(raw: &str) -> HashMap<String, (bool, String)> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(pkg), Some(status), Some(version)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let mut fields = status.split_whitespace();
        // 软件包的选择状态（install、hold 等）不改变它是否已安装。
        let installed = fields.nth(1) == Some("ok") && fields.next() == Some("installed");
        map.insert(
            pkg.trim().to_string(),
            (installed, version.trim().to_string()),
        );
    }
    map
}

fn is_active_state(state: &str) -> bool {
    matches!(state.trim(), "active" | "activating" | "reloading")
}

/// 解析 `systemctl is-active unit...` 输出，每行对应一个单元状态。
pub fn parse_systemctl_output(units: &[&str], raw: &str) -> HashMap<String, bool> {
    let mut lines = raw.lines();
    units
        .iter()
        .map(|&unit| (unit.to_owned(), lines.next().is_some_and(is_active_state)))
        .collect()
}

pub fn systemd_available() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

pub fn apt_available() -> bool {
    find_exe("apt-get") && find_exe("dpkg") && find_exe("dpkg-query")
}

fn find_exe(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

pub fn is_root() -> bool {
    // SAFETY: geteuid 无副作用。
    unsafe { libc::geteuid() == 0 }
}

fn query_packages(packages: &[&str]) -> HashMap<String, (bool, String)> {
    let out = Command::new("dpkg-query")
        .args(["-W", "-f=${Package}\\t${Status}\\t${Version}\\n"])
        .args(packages)
        .env("LC_ALL", "C")
        .output();
    match out {
        // 某个包不存在时 dpkg-query 退出 1，stdout 仍包含其余包的状态。
        Ok(out) if matches!(out.status.code(), Some(0 | 1)) => {
            parse_dpkg_output(&String::from_utf8_lossy(&out.stdout))
        }
        _ => HashMap::new(),
    }
}

fn package_info(
    recipe: &Recipe,
    dpkg: &mut HashMap<String, (bool, String)>,
    policy: &mut HashMap<String, (String, String)>,
    service_active: bool,
) -> ProbeInfo {
    let (installed, version) = dpkg.remove(recipe.package).unwrap_or_default();
    ProbeInfo {
        installed,
        version: if installed { version } else { String::new() },
        candidate: policy
            .remove(recipe.package)
            .map_or_else(String::new, |(_, v)| v),
        service_active: installed && service_active,
    }
}

/// 探测全部受控配方（dpkg-query、apt-cache policy 和 systemctl 各批量调用一次）。
pub fn probe_all() -> HashMap<String, ProbeInfo> {
    let packages: Vec<&str> = RECIPES.iter().map(|r| r.package).collect();
    let mut dpkg = query_packages(&packages);
    let mut policy = apt_cache_candidates(&packages);
    let states = if systemd_available() {
        let units: Vec<&str> = RECIPES.iter().filter_map(|r| r.service).collect();
        Command::new("systemctl")
            .arg("is-active")
            .args(&units)
            .output()
            .ok()
            .map(|out| parse_systemctl_output(&units, &String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    RECIPES
        .iter()
        .map(|recipe| {
            let active = recipe
                .service
                .and_then(|unit| states.get(unit))
                .copied()
                .unwrap_or(false);
            (
                recipe.id.to_owned(),
                package_info(recipe, &mut dpkg, &mut policy, active),
            )
        })
        .collect()
}

pub fn probe_one(recipe: &Recipe) -> ProbeInfo {
    let packages = [recipe.package];
    let mut dpkg = query_packages(&packages);
    let mut policy = apt_cache_candidates(&packages);
    let mut info = package_info(recipe, &mut dpkg, &mut policy, false);
    if info.installed
        && systemd_available()
        && let Some(unit) = recipe.service
        && let Ok(out) = Command::new("systemctl").args(["is-active", unit]).output()
    {
        info.service_active = is_active_state(&String::from_utf8_lossy(&out.stdout));
    }
    info
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdSpec {
    pub program: &'static str,
    pub args: Vec<String>,
}

impl CmdSpec {
    fn new(program: &'static str, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

fn awk_env(cmd: &mut Command) {
    cmd.env("DEBIAN_FRONTEND", "noninteractive")
        .env("APT_LISTCHANGES_FRONTEND", "none")
        .env("LC_ALL", "C");
}

/// 安装命令序列：刷新索引 → 受控安装（保留已有配置）→ 启用并启动 systemd 服务。
pub fn install_commands(recipe: &Recipe) -> Vec<CmdSpec> {
    let mut cmds = vec![
        CmdSpec::new("apt-get", &["update"]),
        CmdSpec::new(
            "apt-get",
            &[
                "install",
                "-y",
                "--no-install-recommends",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                recipe.package,
            ],
        ),
    ];
    if systemd_available()
        && let Some(unit) = recipe.service
    {
        cmds.push(CmdSpec::new("systemctl", &["enable", "--now", unit]));
    }
    cmds
}

/// 卸载命令序列：先停服务（如有）→ apt-get remove（保留配置与数据，不执行 autoremove）。
pub fn uninstall_commands(recipe: &Recipe, service_active: bool) -> Vec<CmdSpec> {
    let mut cmds = Vec::new();
    if systemd_available()
        && service_active
        && let Some(unit) = recipe.service
    {
        cmds.push(CmdSpec::new("systemctl", &["stop", unit]));
    }
    cmds.push(CmdSpec::new("apt-get", &["remove", "-y", recipe.package]));
    cmds
}

pub fn service_command(recipe: &Recipe, action: &str) -> Option<CmdSpec> {
    let unit = recipe.service?;
    if !matches!(action, "start" | "stop" | "restart") {
        return None;
    }
    Some(CmdSpec::new("systemctl", &[action, unit]))
}

fn run_spec(spec: &CmdSpec) -> Result<(), String> {
    let mut cmd = Command::new(spec.program);
    cmd.args(&spec.args);
    if spec.program == "apt-get" {
        awk_env(&mut cmd);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("{} 执行失败: {e}", spec.program))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let short: String = detail.chars().take(300).collect();
    Err(format!(
        "{} {} 失败（{}）：{short}",
        spec.program,
        spec.args.join(" "),
        out.status.code().unwrap_or(-1)
    ))
}

pub fn run_commands(specs: &[CmdSpec]) -> Result<(), String> {
    for spec in specs {
        run_spec(spec)?;
    }
    Ok(())
}

pub fn validate_recipes() -> bool {
    RECIPES.iter().all(|r| {
        valid_package_name(r.package)
            && !r.id.is_empty()
            && r.service.is_none_or(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_are_valid_and_unique() {
        assert!(validate_recipes());
        let mut ids: Vec<&str> = recipes().iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), recipes().len());
        let apps: Vec<String> = recipes().iter().map(app_id).collect();
        assert!(apps.contains(&"sys.nginx".to_string()));
        assert!(apps.contains(&"sys.docker-engine".to_string()));
        assert!(recipe_from_app_id("sys.redis").is_some());
        assert!(recipe_from_app_id("sys.missing").is_none());
    }

    #[test]
    fn parses_dpkg_and_systemctl_outputs() {
        let raw = "nginx\thold ok installed\t1.22.1-9\nredis-server\tdeinstall ok config-files\t5:7.0\nbroken\tinstall ok half-configured\t1.0\n";
        let map = parse_dpkg_output(raw);
        assert_eq!(map.get("nginx"), Some(&(true, "1.22.1-9".to_string())));
        assert_eq!(map.get("redis-server"), Some(&(false, "5:7.0".to_string())));
        assert_eq!(map.get("broken"), Some(&(false, "1.0".to_string())));
        let units = ["nginx", "redis-server", "caddy"];
        let states = parse_systemctl_output(&units, "active\ninactive\nactivating\n");
        assert_eq!(states.get("nginx"), Some(&true));
        assert_eq!(states.get("redis-server"), Some(&false));
        assert_eq!(states.get("caddy"), Some(&true));
        assert_eq!(
            parse_systemctl_output(&["missing"], "unknown\n").get("missing"),
            Some(&false)
        );
    }

    #[test]
    fn commands_use_fixed_argv_without_shell() {
        let nginx = find_recipe("nginx").unwrap();
        let install = install_commands(nginx);
        assert_eq!(install[0].program, "apt-get");
        assert_eq!(install[0].args, vec!["update"]);
        assert_eq!(install[1].args[0], "install");
        assert!(install[1].args.contains(&"nginx".to_string()));
        assert!(
            install[1]
                .args
                .contains(&"--no-install-recommends".to_string())
        );
        assert!(
            install
                .iter()
                .all(|c| c.program == "apt-get" || c.program == "systemctl")
        );
        let uninstall = uninstall_commands(nginx, false);
        assert_eq!(uninstall.len(), 1);
        assert_eq!(uninstall[0].args, vec!["remove", "-y", "nginx"]);
        let uninstall_active = uninstall_commands(nginx, true);
        if systemd_available() {
            assert_eq!(uninstall_active.len(), 2);
            assert_eq!(uninstall_active[0].program, "systemctl");
            assert_eq!(uninstall_active[0].args, vec!["stop", "nginx"]);
        }
        let svc = service_command(nginx, "restart").unwrap();
        assert_eq!(svc.args, vec!["restart", "nginx"]);
        assert!(service_command(nginx, "bogus").is_none());
    }

    #[test]
    fn parses_batched_apt_policy_with_missing_versions() {
        let raw = "nginx:\n  Installed: 1.24.0-2ubuntu7\n  Candidate: 1.26.0-1\n  Version table:\n    1.26.0-1 500\nredis-server:\n\tInstalled: (none)\n\tCandidate: 5:7.0.15-1\ncaddy:\n  Installed: (none)\n  Candidate: (none)\n";
        let map = parse_apt_policy(raw);
        assert_eq!(
            map.get("nginx"),
            Some(&("1.24.0-2ubuntu7".to_string(), "1.26.0-1".to_string()))
        );
        assert_eq!(
            map.get("redis-server"),
            Some(&(String::new(), "5:7.0.15-1".to_string()))
        );
        assert_eq!(map.get("caddy"), Some(&(String::new(), String::new())));
        assert!(!map.contains_key("postgresql"));
    }

    #[test]
    fn upgrade_commands_keep_config_and_only_restart_active_service() {
        let nginx = find_recipe("nginx").unwrap();
        let (upgrade, restart) = update_commands(nginx);
        assert_eq!(upgrade.program, "apt-get");
        assert_eq!(
            upgrade.args,
            [
                "install",
                "--only-upgrade",
                "-y",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "nginx",
            ]
        );
        assert_eq!(
            restart,
            systemd_available().then(|| CmdSpec::new("systemctl", &["try-restart", "nginx"]))
        );
    }

    #[test]
    fn apt_search_distinguishes_ftp_from_sftp() {
        let ftp = descriptor(find_recipe("vsftpd").unwrap());
        assert_eq!(ftp.category, "storage");
        assert!(ftp.tags.iter().any(|tag| tag == "ftp"));
        assert!(!ftp.tags.iter().any(|tag| tag == "sftp"));
    }

    #[test]
    fn descriptor_marks_apt_driver_and_requirements() {
        let nginx = find_recipe("nginx").unwrap();
        let d = descriptor(nginx);
        assert_eq!(d.id, "sys.nginx");
        assert!(d.tags.iter().any(|t| t == "apt"));
        let variant = &d.variants[0];
        assert_eq!(variant.driver, DriverKind::Apt);
        assert_eq!(
            variant.delivery,
            Delivery::Apt {
                recipe_id: "nginx".to_string()
            }
        );
        assert!(variant.requirements.contains(&Requirement::Capability {
            id: "cap.apt".to_string()
        }));
        assert_eq!(variant.cardinality, Cardinality::Singleton);
    }
}
