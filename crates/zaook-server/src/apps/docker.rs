//! V3 Docker 应用市场：受控 Compose 模板、实例目录与 DockerDriver 命令执行。

use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

use serde::Serialize;
use serde_json::Value;

use crate::apps::{
    apt,
    model::{
        AppDescriptor, AppVariant, Cardinality, Delivery, DriverKind, Requirement,
        ResourceRequirements, RiskLevel,
    },
};

#[derive(Debug, Clone, Copy)]
pub struct DockerRecipe {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub image: &'static str,
    /// 受控镜像标签，首项是默认发布通道。
    pub versions: &'static [&'static str],
    /// (host_port, container_port)，仅绑定 127.0.0.1。
    pub ports: &'static [(&'static str, &'static str)],
    /// (instance relative host dir, container path)。
    pub volumes: &'static [(&'static str, &'static str)],
    pub env: &'static [(&'static str, &'static str)],
    /// 需要生成随机值并写入 .env 的键。
    pub secrets: &'static [&'static str],
    pub memory: &'static str,
    pub risk: RiskLevel,
    pub min_memory_mb: u32,
    pub min_disk_mb: u32,
}

const RECIPES: &[DockerRecipe] = &[
    DockerRecipe {
        id: "nginx",
        name: "Nginx",
        description: "容器化 Nginx Web 服务器与反向代理（Docker 部署，数据保存在实例目录）",
        category: "web",
        image: "nginx",
        versions: &["1.27-alpine", "1.26-alpine", "1.25-alpine"],
        ports: &[("8080", "80")],
        volumes: &[("./data/html", "/usr/share/nginx/html")],
        env: &[],
        secrets: &[],
        memory: "128m",
        risk: RiskLevel::High,
        min_memory_mb: 64,
        min_disk_mb: 80,
    },
    DockerRecipe {
        id: "caddy",
        name: "Caddy",
        description: "容器化 Caddy 自动 HTTPS Web 服务器（Docker 部署）",
        category: "web",
        image: "caddy",
        versions: &["2.8-alpine", "2.7-alpine", "2.6-alpine"],
        ports: &[("8081", "80"), ("8443", "443")],
        volumes: &[("./data/caddy", "/data"), ("./data/config", "/config")],
        env: &[],
        secrets: &[],
        memory: "128m",
        risk: RiskLevel::High,
        min_memory_mb: 64,
        min_disk_mb: 80,
    },
    DockerRecipe {
        id: "redis",
        name: "Redis",
        description: "容器化 Redis 内存键值数据库（Docker 部署）",
        category: "database",
        image: "redis",
        versions: &["7.4-alpine", "7.2-alpine", "7.0-alpine"],
        ports: &[("6380", "6379")],
        volumes: &[("./data", "/data")],
        env: &[],
        secrets: &[],
        memory: "128m",
        risk: RiskLevel::Medium,
        min_memory_mb: 64,
        min_disk_mb: 40,
    },
    DockerRecipe {
        id: "mariadb",
        name: "MariaDB",
        description: "容器化 MariaDB 关系数据库（Docker 部署，自动生成随机会话密码）",
        category: "database",
        image: "mariadb",
        versions: &["11.4", "11.2", "10.11"],
        ports: &[("3307", "3306")],
        volumes: &[("./data", "/var/lib/mysql")],
        env: &[("MARIADB_DATABASE", "zaook"), ("MARIADB_USER", "zaook")],
        secrets: &["MARIADB_ROOT_PASSWORD", "MARIADB_PASSWORD"],
        memory: "512m",
        risk: RiskLevel::High,
        min_memory_mb: 512,
        min_disk_mb: 500,
    },
    DockerRecipe {
        id: "postgresql",
        name: "PostgreSQL",
        description: "容器化 PostgreSQL 数据库（Docker 部署，自动生成随机密码）",
        category: "database",
        image: "postgres",
        versions: &["16-alpine", "15-alpine", "14-alpine"],
        ports: &[("5433", "5432")],
        volumes: &[("./data", "/var/lib/postgresql/data")],
        env: &[("POSTGRES_DB", "zaook"), ("POSTGRES_USER", "zaook")],
        secrets: &["POSTGRES_PASSWORD"],
        memory: "512m",
        risk: RiskLevel::High,
        min_memory_mb: 512,
        min_disk_mb: 500,
    },
    DockerRecipe {
        id: "mysql",
        name: "MySQL",
        description: "容器化 MySQL 8 数据库（仅支持 Docker 部署，自动生成随机密码）",
        category: "database",
        image: "mysql",
        versions: &["8.4", "8.0", "5.7"],
        ports: &[("3308", "3306")],
        volumes: &[("./data", "/var/lib/mysql")],
        env: &[("MYSQL_DATABASE", "zaook"), ("MYSQL_USER", "zaook")],
        secrets: &["MYSQL_ROOT_PASSWORD", "MYSQL_PASSWORD"],
        memory: "512m",
        risk: RiskLevel::High,
        min_memory_mb: 512,
        min_disk_mb: 500,
    },
    DockerRecipe {
        id: "uptime-kuma",
        name: "Uptime Kuma",
        description: "自托管站点与服务可用性监控（Docker 部署）",
        category: "monitor",
        image: "louislam/uptime-kuma",
        versions: &["1", "1.23.16"],
        ports: &[("3001", "3001")],
        volumes: &[("./data", "/app/data")],
        env: &[],
        secrets: &[],
        memory: "256m",
        risk: RiskLevel::Medium,
        min_memory_mb: 128,
        min_disk_mb: 100,
    },
    DockerRecipe {
        id: "ntfy",
        name: "ntfy",
        description: "自托管 HTTP 推送通知服务（Docker 部署）",
        category: "monitor",
        image: "binwiederhier/ntfy",
        versions: &["v2.11.0", "v2.10.0", "v2.9.0"],
        ports: &[("2586", "80")],
        volumes: &[("./data", "/var/cache/ntfy")],
        env: &[],
        secrets: &[],
        memory: "128m",
        risk: RiskLevel::Medium,
        min_memory_mb: 64,
        min_disk_mb: 60,
    },
    DockerRecipe {
        id: "gitea",
        name: "Gitea",
        description: "轻量自托管 Git 代码托管服务（Docker 部署）",
        category: "system",
        image: "gitea/gitea",
        versions: &["1.22", "1.21", "1.20"],
        ports: &[("3000", "3000")],
        volumes: &[("./data", "/data")],
        env: &[
            ("GITEA__database__DB_TYPE", "sqlite3"),
            ("GITEA__server__HTTP_PORT", "3000"),
        ],
        secrets: &[],
        memory: "512m",
        risk: RiskLevel::Medium,
        min_memory_mb: 256,
        min_disk_mb: 200,
    },
    DockerRecipe {
        id: "freshrss",
        name: "FreshRSS",
        description: "自托管 RSS 阅读器（Docker 部署）",
        category: "system",
        image: "freshrss/freshrss",
        versions: &["1.24", "1.23", "1.22"],
        ports: &[("8088", "80")],
        volumes: &[("./data", "/var/www/FreshRSS/data")],
        env: &[],
        secrets: &[],
        memory: "256m",
        risk: RiskLevel::Medium,
        min_memory_mb: 128,
        min_disk_mb: 80,
    },
];

pub fn recipes() -> &'static [DockerRecipe] {
    RECIPES
}

pub fn find_recipe(id: &str) -> Option<&'static DockerRecipe> {
    RECIPES.iter().find(|r| r.id == id)
}

pub fn is_dual(recipe: &DockerRecipe) -> bool {
    apt::find_recipe(recipe.id).is_some()
}

/// 统一应用 ID：与系统配方同 id 的双模应用沿用 `sys.*`，纯 Docker 应用使用 `docker.*`。
pub fn app_id_of(recipe: &DockerRecipe) -> String {
    if let Some(system) = apt::find_recipe(recipe.id) {
        apt::app_id(system)
    } else {
        format!("docker.{}", recipe.id)
    }
}

pub fn pure_recipe_from_app_id(app_id: &str) -> Option<&'static DockerRecipe> {
    app_id
        .strip_prefix("docker.")
        .and_then(find_recipe)
        .filter(|r| !is_dual(r))
}

pub fn recipe_for_app(app_id: &str) -> Option<&'static DockerRecipe> {
    if let Some(recipe) = pure_recipe_from_app_id(app_id) {
        return Some(recipe);
    }
    let sys_id = app_id.strip_prefix("sys.")?;
    find_recipe(sys_id).filter(|r| is_dual(r))
}

pub fn instance_id(recipe: &DockerRecipe) -> String {
    format!("docker:{}:default", recipe.id)
}

pub fn project_name(recipe: &DockerRecipe) -> String {
    format!("zaook-{}", recipe.id.replace('.', "-"))
}

pub fn instance_dir(recipe: &DockerRecipe) -> PathBuf {
    let root = env::var_os("ZAAOK_APPS_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/zaook/apps/instances"));
    root.join(format!("docker-{}", recipe.id))
}

pub fn compose_path(recipe: &DockerRecipe) -> PathBuf {
    instance_dir(recipe).join("compose.yaml")
}

pub fn env_path(recipe: &DockerRecipe) -> PathBuf {
    instance_dir(recipe).join(".env")
}

pub fn docker_variant(recipe: &DockerRecipe) -> AppVariant {
    AppVariant {
        id: "docker".to_string(),
        driver: DriverKind::Docker,
        delivery: Delivery::Docker {
            template_id: recipe.id.to_string(),
        },
        supported_os: vec!["debian".to_string(), "ubuntu".to_string()],
        requirements: vec![
            Requirement::Capability {
                id: "cap.docker.api".to_string(),
            },
            Requirement::Capability {
                id: "cap.docker.compose.v2".to_string(),
            },
        ],
        recommends: Vec::new(),
        conflicts: Vec::new(),
        provides: vec![format!("container.{}", recipe.id)],
        permissions: vec!["docker.manage".to_string()],
        resources: ResourceRequirements {
            min_memory_mb: recipe.min_memory_mb,
            recommended_memory_mb: recipe.min_memory_mb,
            min_disk_mb: recipe.min_disk_mb,
        },
        cardinality: Cardinality::Singleton,
        versions: recipe
            .versions
            .iter()
            .map(|tag| (*tag).to_owned())
            .collect(),
    }
}

pub fn descriptor(recipe: &DockerRecipe) -> AppDescriptor {
    let mut tags = vec!["docker".to_string(), "container".to_string()];
    if recipe.category == "web" {
        tags.push("web".to_string());
    }
    AppDescriptor {
        id: app_id_of(recipe),
        module_id: None,
        name: recipe.name.to_string(),
        description: recipe.description.to_string(),
        category: recipe.category.to_string(),
        version: "docker".to_string(),
        core: false,
        risk: recipe.risk,
        tags,
        page_slugs: Vec::new(),
        route_prefixes: Vec::new(),
        variants: vec![docker_variant(recipe)],
    }
}

pub fn compose_yaml_with_tag(
    recipe: &DockerRecipe,
    app_id: &str,
    instance_id: &str,
    tag: &str,
) -> String {
    let mut out = String::new();
    out.push_str("services:\n  app:\n");
    out.push_str(&format!("    image: {}:{tag}\n", recipe.image));
    out.push_str(&format!("    container_name: zaook-{}\n", recipe.id));
    out.push_str("    restart: unless-stopped\n");
    out.push_str("    labels:\n");
    out.push_str(&format!("      io.zaook.app: \"{app_id}\"\n"));
    out.push_str(&format!("      io.zaook.instance: \"{instance_id}\"\n"));
    out.push_str(&format!("      io.zaook.template: \"{}\"\n", recipe.id));
    if !recipe.ports.is_empty() {
        out.push_str("    ports:\n");
        for (host, container) in recipe.ports {
            out.push_str(&format!("      - \"127.0.0.1:{host}:{container}\"\n"));
        }
    }
    if !recipe.volumes.is_empty() {
        out.push_str("    volumes:\n");
        for (host, container) in recipe.volumes {
            out.push_str(&format!("      - \"{host}:{container}\"\n"));
        }
    }
    if !recipe.env.is_empty() || !recipe.secrets.is_empty() {
        out.push_str("    environment:\n");
        for (key, value) in recipe.env {
            out.push_str(&format!("      {key}: \"{value}\"\n"));
        }
        for key in recipe.secrets {
            out.push_str(&format!("      {key}: \"${{{key}}}\"\n"));
        }
    }
    out.push_str(&format!("    mem_limit: {}\n", recipe.memory));
    out.push_str("  \n");
    out
}

/// 仅补充缺少的密钥，不改写已有值、其他配置或注释。
fn merge_env(existing: &str, secrets: &[&str]) -> Option<String> {
    let mut merged: Option<String> = None;
    for key in secrets {
        let present = existing.lines().any(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("export ").unwrap_or(line);
            line.split_once('=')
                .is_some_and(|(name, _)| name.trim() == *key)
        });
        if !present {
            let out = merged.get_or_insert_with(|| existing.to_owned());
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(key);
            out.push('=');
            out.push_str(&crate::auth::random_hex(16));
            out.push('\n');
        }
    }
    merged
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn write_instance_file(path: &Path, content: &str) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", crate::auth::random_hex(8)));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(content.as_bytes())
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub struct PreparedInstance {
    compose: PathBuf,
    previous_compose: Option<String>,
}

impl PreparedInstance {
    fn restore_compose(&self) -> io::Result<()> {
        if let Some(previous) = &self.previous_compose {
            write_instance_file(&self.compose, previous)
        } else {
            fs::remove_file(&self.compose)
        }
    }
}

pub fn prepare_instance_files_with_tag(
    recipe: &DockerRecipe,
    app_id: &str,
    tag: &str,
) -> Result<PreparedInstance, String> {
    prepare_instance_files(&instance_dir(recipe), recipe, app_id, tag)
}

fn prepare_instance_files(
    dir: &Path,
    recipe: &DockerRecipe,
    app_id: &str,
    tag: &str,
) -> Result<PreparedInstance, String> {
    fs::create_dir_all(dir.join("data")).map_err(|e| format!("创建实例数据目录失败: {e}"))?;
    for (host, _) in recipe.volumes {
        if let Some(rel) = host.strip_prefix("./")
            && rel.split('/').next() == Some("data")
        {
            fs::create_dir_all(dir.join(rel)).map_err(|e| format!("创建卷目录失败: {e}"))?;
        }
    }

    let compose = dir.join("compose.yaml");
    let previous_compose =
        read_optional(&compose).map_err(|e| format!("读取 compose 文件失败: {e}"))?;
    let env = dir.join(".env");
    let existing = read_optional(&env).map_err(|e| format!("读取环境变量文件失败: {e}"))?;
    if let Some(merged) = merge_env(existing.as_deref().unwrap_or_default(), recipe.secrets) {
        write_instance_file(&env, &merged).map_err(|e| format!("写入环境变量文件失败: {e}"))?;
    } else if existing.is_none() {
        write_instance_file(&env, "").map_err(|e| format!("写入环境变量文件失败: {e}"))?;
    } else {
        fs::set_permissions(&env, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("保护环境变量文件失败: {e}"))?;
    }
    let yaml = compose_yaml_with_tag(recipe, app_id, &instance_id(recipe), tag);
    write_instance_file(&compose, &yaml).map_err(|e| format!("写入 compose 文件失败: {e}"))?;
    Ok(PreparedInstance {
        compose,
        previous_compose,
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DockerProbe {
    pub deployed: bool,
    pub running: bool,
    pub tag: Option<String>,
}

pub fn parse_ps_output(raw: &str) -> HashMap<String, DockerProbe> {
    let mut map: HashMap<String, DockerProbe> = HashMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((instance, rest)) = line.split_once('|') else {
            continue;
        };
        let instance = instance.trim();
        if instance.is_empty() {
            continue;
        }
        let running = rest
            .split('|')
            .next()
            .is_some_and(|state| state.trim() == "running");
        let entry = map.entry(instance.to_string()).or_default();
        entry.deployed = true;
        entry.running |= running;
    }
    map
}

fn probe_containers(label_filter: &str) -> Result<HashMap<String, DockerProbe>, String> {
    let out = Command::new(crate::docker::binary())
        .args([
            "ps",
            "-a",
            "--filter",
            label_filter,
            "--format",
            "{{.Label \"io.zaook.instance\"}}|{{.State}}",
        ])
        .output();
    match out {
        Ok(out) if out.status.success() => {
            Ok(parse_ps_output(&String::from_utf8_lossy(&out.stdout)))
        }
        Ok(_) => Err("无法读取 Docker 容器状态".to_string()),
        Err(err) => Err(format!("读取 Docker 容器状态失败：{err}")),
    }
}

pub fn probe_all() -> HashMap<String, DockerProbe> {
    let mut probes = probe_containers("label=io.zaook.instance").unwrap_or_default();
    for recipe in RECIPES {
        if let Some(probe) = probes.get_mut(&instance_id(recipe)) {
            probe.tag = current_tag(recipe);
        }
    }
    probes
}

pub fn probe_instance(recipe: &DockerRecipe) -> Result<DockerProbe, String> {
    let id = instance_id(recipe);
    let mut probe = probe_containers(&format!("label=io.zaook.instance={id}"))?
        .remove(&id)
        .unwrap_or_default();
    if probe.deployed {
        probe.tag = current_tag(recipe);
    }
    Ok(probe)
}

pub fn docker_ready() -> bool {
    Command::new(crate::docker::binary())
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .is_ok_and(|out| out.status.success())
        && Command::new(crate::docker::binary())
            .args(["compose", "version"])
            .output()
            .is_ok_and(|out| out.status.success())
}

fn run_docker(args: &[&str], cwd: &Path) -> Result<(), String> {
    let out = Command::new(crate::docker::binary())
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("执行 docker 失败: {e}"))?;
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
        "docker {} 失败（{}）：{short}",
        args.join(" "),
        out.status.code().unwrap_or(-1)
    ))
}

fn compose_base(recipe: &DockerRecipe) -> (String, String, PathBuf) {
    (
        project_name(recipe),
        instance_dir(recipe).display().to_string(),
        compose_path(recipe),
    )
}

pub fn deploy(recipe: &DockerRecipe, prepared: PreparedInstance) -> Result<(), String> {
    let project = project_name(recipe);
    let dir = prepared
        .compose
        .parent()
        .expect("compose file has an instance directory");
    let result = run_docker(
        &[
            "compose",
            "-p",
            &project,
            "-f",
            "compose.yaml",
            "--env-file",
            ".env",
            "up",
            "-d",
        ],
        dir,
    );
    if let Err(err) = &result
        && let Err(restore) = prepared.restore_compose()
    {
        return Err(format!("{err}；恢复原 Compose 文件失败：{restore}"));
    }
    result
}

pub fn remove(recipe: &DockerRecipe) -> Result<(), String> {
    let (project, dir, compose) = compose_base(recipe);
    let env = env_path(recipe);
    let dir_path = Path::new(&dir);
    if !Path::new(&compose).exists() {
        return Ok(());
    }
    run_docker(
        &[
            "compose",
            "-p",
            &project,
            "-f",
            &compose.display().to_string(),
            "--env-file",
            &env.display().to_string(),
            "down",
        ],
        dir_path,
    )
}

pub fn compose_action(recipe: &DockerRecipe, action: &str) -> Result<(), String> {
    if !matches!(action, "start" | "stop" | "restart") {
        return Err("不支持的容器操作".to_string());
    }
    let (project, dir, compose) = compose_base(recipe);
    let env = env_path(recipe);
    let dir_path = Path::new(&dir);
    run_docker(
        &[
            "compose",
            "-p",
            &project,
            "-f",
            &compose.display().to_string(),
            "--env-file",
            &env.display().to_string(),
            action,
        ],
        dir_path,
    )
}

pub fn changelog_url(recipe: &DockerRecipe) -> &'static str {
    match recipe.id {
        "nginx" => "https://nginx.org/en/CHANGES",
        "caddy" => "https://github.com/caddyserver/caddy/releases",
        "redis" => "https://github.com/redis/redis/releases",
        "mariadb" => "https://mariadb.com/kb/en/mariadb-server-release-dates/",
        "postgresql" => "https://www.postgresql.org/docs/release/",
        "mysql" => "https://dev.mysql.com/doc/relnotes/mysql/8.4/en/",
        "uptime-kuma" => "https://github.com/louislam/uptime-kuma/releases",
        "ntfy" => "https://github.com/binwiederhier/ntfy/releases",
        "gitea" => "https://github.com/go-gitea/gitea/releases",
        "freshrss" => "https://github.com/FreshRSS/FreshRSS/releases",
        _ => "",
    }
}

fn valid_tag(tag: &str) -> bool {
    tag.len() <= 128
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn release_parts(tag: &str) -> Option<([u64; 3], usize, &str)> {
    let (version, flavor) = tag.split_once('-').unwrap_or((tag, ""));
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut numbers = [0; 3];
    let mut len = 0;
    for part in version.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *numbers.get_mut(len)? = part.parse().ok()?;
        len += 1;
    }
    Some((numbers, len, flavor))
}

/// 只比较同一镜像变体的数字版本。浮动通道（如 1）与同分支固定版本
/// （如 1.23.16）无法仅凭标签判断谁更新，不将切换通道误报为升级。
pub fn version_gt(a: &str, b: &str) -> bool {
    let (Some((a, a_len, a_flavor)), Some((b, b_len, b_flavor))) =
        (release_parts(a), release_parts(b))
    else {
        return false;
    };
    let len = a_len.min(b_len);
    a_flavor == b_flavor && a[..len] > b[..len]
}

/// 读取受控 Compose 模板中的镜像标签（不将 digest 或变量当作 tag）。
pub fn parse_compose_tag<'a>(yaml: &'a str, image: &str) -> Option<&'a str> {
    let mut found = None;
    for line in yaml.lines() {
        let Some(token) = line
            .trim_start()
            .strip_prefix("image:")
            .and_then(|value| value.split_ascii_whitespace().next())
        else {
            continue;
        };
        let reference = token
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(token);
        let Some(tag) = reference
            .strip_prefix(image)
            .and_then(|s| s.strip_prefix(':'))
        else {
            continue;
        };
        if !valid_tag(tag) || found.replace(tag).is_some() {
            return None;
        }
    }
    found
}

/// 文件不可读、无标签或标签无法确认时返回 None。
pub fn current_tag(recipe: &DockerRecipe) -> Option<String> {
    let raw = fs::read_to_string(compose_path(recipe)).ok()?;
    parse_compose_tag(&raw, recipe.image).map(str::to_owned)
}

/// 未指定版本时使用首项；显式提供的值必须命中受控列表。
pub fn resolve_tag(
    recipe: &DockerRecipe,
    requested: Option<&Value>,
) -> Result<&'static str, &'static str> {
    let Some(requested) = requested else {
        return Ok(recipe.versions[0]);
    };
    let tag = requested.as_str().map(str::trim);
    recipe
        .versions
        .iter()
        .copied()
        .find(|candidate| Some(*candidate) == tag)
        .ok_or("所选版本不在受控镜像版本列表中")
}

pub fn validate_recipes() -> bool {
    RECIPES.iter().all(|r| {
        !r.id.is_empty()
            && r.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !r.image.is_empty()
            && r.image
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
            && !r.versions.is_empty()
            && r.versions.iter().enumerate().all(|(i, &tag)| {
                valid_tag(tag)
                    && release_parts(tag).is_some()
                    && !r.versions[..i]
                        .iter()
                        .any(|&prior| prior == tag || version_gt(tag, prior))
            })
            && r.ports.iter().all(|(h, c)| {
                h.parse::<u16>().is_ok_and(|p| p >= 1024) && c.parse::<u16>().is_ok_and(|p| p > 0)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_are_valid_and_cover_pure_and_dual() {
        assert!(validate_recipes());
        let mut ids: Vec<&str> = recipes().iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), recipes().len());
        assert_eq!(app_id_of(find_recipe("nginx").unwrap()), "sys.nginx");
        assert_eq!(
            app_id_of(find_recipe("uptime-kuma").unwrap()),
            "docker.uptime-kuma"
        );
        assert!(pure_recipe_from_app_id("docker.gitea").is_some());
        assert!(pure_recipe_from_app_id("docker.nginx").is_none());
        assert!(recipe_for_app("sys.nginx").is_some());
        assert!(recipe_for_app("sys.auth").is_none());
        assert!(is_dual(find_recipe("mariadb").unwrap()));
        assert!(!is_dual(find_recipe("gitea").unwrap()));
    }

    #[test]
    fn compose_contains_labels_safe_bindings_and_memory() {
        let recipe = find_recipe("nginx").unwrap();
        let yaml = compose_yaml_with_tag(
            recipe,
            "sys.nginx",
            &instance_id(recipe),
            recipe.versions[0],
        );
        assert!(yaml.contains("image: nginx:1.27-alpine"));
        assert!(yaml.contains("io.zaook.instance: \"docker:nginx:default\""));
        assert!(yaml.contains("io.zaook.app: \"sys.nginx\""));
        assert!(yaml.contains("127.0.0.1:8080:80"));
        assert!(yaml.contains("mem_limit: 128m"));
        assert!(!yaml.contains("privileged"));
        let db = find_recipe("mariadb").unwrap();
        let yaml = compose_yaml_with_tag(db, "sys.mariadb", &instance_id(db), db.versions[0]);
        assert!(yaml.contains("${MARIADB_ROOT_PASSWORD}"));
        assert!(yaml.contains("${MARIADB_PASSWORD}"));
    }

    #[test]
    fn env_merge_preserves_existing_secrets_and_generates_missing() {
        let existing = "# 保留配置\nOTHER=42\nexport MARIADB_ROOT_PASSWORD='keep me'";
        let merged = merge_env(existing, &["MARIADB_ROOT_PASSWORD", "MARIADB_PASSWORD"]).unwrap();
        assert!(merged.starts_with(existing));
        assert_eq!(merged.matches("MARIADB_ROOT_PASSWORD").count(), 1);
        let line = merged
            .lines()
            .find(|l| l.starts_with("MARIADB_PASSWORD="))
            .unwrap();
        let val = line.split_once('=').unwrap().1;
        assert!(val.len() >= 16);
        assert!(merge_env(&merged, &["MARIADB_ROOT_PASSWORD", "MARIADB_PASSWORD"]).is_none());
    }

    #[test]
    fn ps_output_parses_multiple_containers_per_instance() {
        let raw = "docker:gitea:default|exited|foo\ndocker:redis:default|running|\n";
        let map = parse_ps_output(raw);
        assert_eq!(
            map.get("docker:gitea:default"),
            Some(&DockerProbe {
                deployed: true,
                running: false,
                tag: None,
            })
        );
        assert_eq!(
            map.get("docker:redis:default"),
            Some(&DockerProbe {
                deployed: true,
                running: true,
                tag: None,
            })
        );
        assert!(
            parse_ps_output("docker:redis:default|running|\ndocker:redis:default|exited|")
                .get("docker:redis:default")
                .unwrap()
                .running
        );
    }

    #[test]
    fn descriptors_use_docker_driver_and_dual_variant() {
        let pure = descriptor(find_recipe("uptime-kuma").unwrap());
        assert_eq!(pure.id, "docker.uptime-kuma");
        assert_eq!(pure.variants.len(), 1);
        assert_eq!(pure.variants[0].driver, DriverKind::Docker);
        assert_eq!(
            pure.variants[0].delivery,
            Delivery::Docker {
                template_id: "uptime-kuma".to_string()
            }
        );
        let sys = apt::descriptor(apt::find_recipe("nginx").unwrap());
        assert_eq!(sys.variants.len(), 2);
        assert_eq!(sys.variants[0].driver, DriverKind::Apt);
        assert_eq!(sys.variants[1].driver, DriverKind::Docker);
        assert!(sys.tags.contains(&"docker".to_string()));
    }

    #[test]
    fn compares_only_strictly_higher_versions() {
        assert!(version_gt("1.27-alpine", "1.26-alpine"));
        assert!(!version_gt("1.26-alpine", "1.27-alpine"));
        assert!(version_gt("v2.10.0", "v2.9.0"));
        assert!(version_gt("16-alpine", "15-alpine"));
        assert!(!version_gt("8.4", "8.4"));
        assert!(version_gt("8.4", "8.0"));
        assert!(!version_gt("8.4", "8.4.0"));
        assert!(!version_gt("1", "1.23.16"));
        assert!(!version_gt("1.23.16", "1"));
        assert!(!version_gt("1.27-alpine", "latest"));
        assert!(!version_gt("1.27-alpine", "1.26-bookworm"));
    }

    #[test]
    fn parses_compose_tags_and_rejects_ambiguous_references() {
        let nginx = find_recipe("nginx").unwrap();
        let yaml = compose_yaml_with_tag(nginx, "sys.nginx", &instance_id(nginx), "1.26-alpine");
        assert_eq!(parse_compose_tag(&yaml, nginx.image), Some("1.26-alpine"));
        assert_eq!(
            parse_compose_tag(
                "image: 'other:1'\n    image: \"nginx:1.25-alpine\" # comment\n",
                nginx.image
            ),
            Some("1.25-alpine")
        );
        for yaml in [
            "image: nginx",
            "image: nginx:1.26@sha256:1234",
            "image: nginx:${TAG}",
            "image: nginx-proxy:1.26",
            "image: nginx:1.26\nimage: nginx:1.27",
        ] {
            assert_eq!(parse_compose_tag(yaml, nginx.image), None);
        }
    }

    #[test]
    fn resolves_default_and_explicit_versions_without_silent_fallback() {
        let nginx = find_recipe("nginx").unwrap();
        assert_eq!(resolve_tag(nginx, None), Ok("1.27-alpine"));
        assert_eq!(
            resolve_tag(nginx, Some(&Value::from(" 1.26-alpine "))),
            Ok("1.26-alpine")
        );
        for version in [
            Value::Null,
            Value::from(126),
            Value::from(""),
            Value::from("evil"),
        ] {
            assert!(resolve_tag(nginx, Some(&version)).is_err());
        }
    }

    #[test]
    fn restoring_compose_preserves_data_and_environment() {
        let dir = env::temp_dir().join(format!("zaook-app-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("data")).unwrap();
        fs::write(dir.join("data/db"), "existing data").unwrap();
        let recipe = find_recipe("mariadb").unwrap();
        let env = "MARIADB_ROOT_PASSWORD='keep me'\nMARIADB_PASSWORD=original\nEXTRA=custom\n";
        fs::write(dir.join(".env"), env).unwrap();
        let original = compose_yaml_with_tag(recipe, "sys.mariadb", &instance_id(recipe), "11.2");
        fs::write(dir.join("compose.yaml"), &original).unwrap();

        let prepared = prepare_instance_files(&dir, recipe, "sys.mariadb", "11.4").unwrap();
        let changed = fs::read_to_string(dir.join("compose.yaml")).unwrap();
        assert_eq!(parse_compose_tag(&changed, recipe.image), Some("11.4"));
        prepared.restore_compose().unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("compose.yaml")).unwrap(),
            original
        );
        assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), env);
        assert_eq!(
            fs::read_to_string(dir.join("data/db")).unwrap(),
            "existing data"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
