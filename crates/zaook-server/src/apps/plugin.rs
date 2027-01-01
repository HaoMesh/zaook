//! V4 第三方插件运行时：manifest 校验、安装/卸载、能力授权、子进程 JSON-RPC 与宿主声明式 UI 数据。

use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::apps::model::{
    AppDescriptor, AppVariant, Cardinality, Delivery, DriverKind, ResourceRequirements, RiskLevel,
};

const BUNDLED_MANIFEST: &str = include_str!("../../assets/plugins/hello/manifest.toml");
const BUNDLED_SCRIPT: &str = include_str!("../../assets/plugins/hello/run.sh");
const MAX_FILE_BYTES: usize = 512 * 1024;
const MAX_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const INVOKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT_BYTES: u64 = 64 * 1024;
const PLUGIN_MEMORY_BYTES: u64 = 512 * 1024 * 1024;
const PLUGIN_FSIZE_BYTES: u64 = 64 * 1024 * 1024;
const PLUGIN_NOFILE: u64 = 64;
const PLUGIN_NPROC: u64 = 16;
const ISOLATED_GRANTS: &[&str] = &["notify.send", "tasks.submit"];

/// Only capabilities with an enforced host boundary may be granted to a plugin.
/// Filesystem, systemd and outbound-network capabilities are rejected until
/// directory, network and privilege isolation are implemented.
fn check_isolated_grants(grants: &[String]) -> Result<(), String> {
    for grant in grants {
        if !ISOLATED_GRANTS.contains(&grant.as_str()) {
            return Err(format!(
                "插件能力 {grant} 尚未实现宿主隔离，已拒绝执行；仅支持 {}",
                ISOLATED_GRANTS.join(", ")
            ));
        }
    }
    Ok(())
}

fn apply_process_isolation(cmd: &mut Command) {
    for (key, _) in env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("ZAOOK_")
            || matches!(
                key.as_ref(),
                "DATABASE_URL" | "LD_PRELOAD" | "LD_AUDIT" | "BASH_ENV" | "ENV"
            )
        {
            cmd.env_remove(key.as_ref());
        }
    }
    cmd.env("PATH", "/usr/bin:/bin");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let limits = [
            (libc::RLIMIT_CPU, 8u64, 10u64),
            (libc::RLIMIT_AS, PLUGIN_MEMORY_BYTES, PLUGIN_MEMORY_BYTES),
            (libc::RLIMIT_FSIZE, PLUGIN_FSIZE_BYTES, PLUGIN_FSIZE_BYTES),
            (libc::RLIMIT_NOFILE, PLUGIN_NOFILE, PLUGIN_NOFILE),
        ];
        // SAFETY: only async-signal-safe setsid/setrlimit calls, no allocations or locks.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for (resource, soft, hard) in limits {
                    let rlim = libc::rlimit {
                        rlim_cur: soft as libc::rlim_t,
                        rlim_max: hard as libc::rlim_t,
                    };
                    if libc::setrlimit(resource, &rlim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                let nproc = libc::rlimit {
                    rlim_cur: PLUGIN_NPROC as libc::rlim_t,
                    rlim_max: PLUGIN_NPROC as libc::rlim_t,
                };
                let _ = libc::setrlimit(libc::RLIMIT_NPROC, &nproc);
                Ok(())
            });
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if pid <= i32::MAX as u32 {
        // SAFETY: targets only the process group started by apply_process_isolation.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_risk")]
    pub risk: RiskLevel,
    pub executable: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_category() -> String {
    "tools".to_string()
}

fn default_risk() -> RiskLevel {
    RiskLevel::Low
}

impl PluginManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty()
            || self.id.len() > 32
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err("插件 id 仅允许小写字母、数字、- 与 _，且不超过 32 字符".into());
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 64 {
            return Err("插件名称不能为空且不超过 64 字符".into());
        }
        if self.description.chars().count() > 256 {
            return Err("插件描述不超过 256 字符".into());
        }
        if self.version.trim().is_empty()
            || self.version.len() > 32
            || !self
                .version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        {
            return Err("插件版本号不合法".into());
        }
        if self.category.len() > 24
            || !self
                .category
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '-')
        {
            return Err("插件分类不合法".into());
        }
        if !safe_relative(&self.executable) {
            return Err("插件入口 executable 必须是插件目录内的安全相对路径".into());
        }
        for cap in &self.capabilities {
            if !valid_capability(cap) {
                return Err(format!("不支持的能力声明：{cap}"));
            }
        }
        Ok(())
    }
}

pub fn valid_capability(cap: &str) -> bool {
    if cap.len() > 256 || cap.chars().any(char::is_control) {
        return false;
    }
    if matches!(cap, "net.outbound" | "tasks.submit" | "notify.send") {
        return true;
    }
    for prefix in ["fs.read:", "fs.write:", "systemd.read:", "systemd.manage:"] {
        if let Some(rest) = cap.strip_prefix(prefix) {
            return !rest.trim().is_empty();
        }
    }
    false
}

pub fn safe_relative(path: &str) -> bool {
    if path.is_empty() || path.len() > 256 || path.starts_with('/') {
        return false;
    }
    let p = Path::new(path);
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_)) || matches!(c, Component::CurDir))
    {
        return false;
    }
    !path
        .chars()
        .any(|c| c.is_control() || c == '\\' || c == ':' || c == '*' || c == '?')
}

pub fn plugins_root() -> PathBuf {
    env::var_os("ZAAOK_PLUGINS_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/zaook/plugins"))
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledPlugin {
    pub dir: PathBuf,
    pub manifest: PluginManifest,
    pub grants: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginFile {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub executable: bool,
}

fn read_grants(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(".grants.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

fn read_enabled(dir: &Path) -> bool {
    fs::read_to_string(dir.join(".state.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
        .unwrap_or(true)
}

pub fn set_enabled(plugin: &InstalledPlugin, enabled: bool) -> Result<(), String> {
    let path = plugin.dir.join(".state.json");
    fs::write(&path, json!({"enabled": enabled}).to_string())
        .map_err(|e| format!("写入插件状态失败: {e}"))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn load_dir(dir: &Path) -> Option<InstalledPlugin> {
    let raw = fs::read_to_string(dir.join("manifest.toml")).ok()?;
    let manifest: PluginManifest = toml::from_str(&raw).ok()?;
    manifest.validate().ok()?;
    let exe = dir.join(&manifest.executable);
    let meta = fs::metadata(&exe).ok()?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let grants = read_grants(dir);
    let enabled = read_enabled(dir);
    Some(InstalledPlugin {
        dir: dir.to_path_buf(),
        manifest,
        grants,
        enabled,
    })
}

pub fn list_installed() -> Vec<InstalledPlugin> {
    let root = plugins_root();
    let Ok(rd) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(plugin) = load_dir(&path)
        {
            out.push(plugin);
        }
    }
    out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    out
}

pub fn find_installed(id: &str) -> Option<InstalledPlugin> {
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        || id.is_empty()
    {
        return None;
    }
    load_dir(&plugins_root().join(id))
}

pub fn app_id_for(plugin_id: &str) -> String {
    format!("plugin.{plugin_id}")
}

pub fn plugin_id_from_app_id(app_id: &str) -> Option<&str> {
    app_id.strip_prefix("plugin.")
}

pub fn descriptor(plugin: &InstalledPlugin) -> AppDescriptor {
    let m = &plugin.manifest;
    let mut tags = vec!["plugin".to_string()];
    if m.category != "tools" {
        tags.push(m.category.clone());
    }
    AppDescriptor {
        id: app_id_for(&m.id),
        module_id: None,
        name: m.name.clone(),
        description: m.description.clone(),
        category: "plugin".to_string(),
        version: m.version.clone(),
        core: false,
        risk: m.risk,
        tags,
        page_slugs: Vec::new(),
        route_prefixes: Vec::new(),
        variants: vec![AppVariant {
            id: "plugin".to_string(),
            driver: DriverKind::Plugin,
            delivery: Delivery::Plugin {
                plugin_id: m.id.clone(),
                entrypoint: m.executable.clone(),
            },
            supported_os: vec!["debian".to_string(), "ubuntu".to_string()],
            requirements: Vec::new(),
            recommends: Vec::new(),
            conflicts: Vec::new(),
            provides: vec![format!("plugin.{}", m.id)],
            permissions: m.capabilities.clone(),
            resources: ResourceRequirements::default(),
            cardinality: Cardinality::Singleton,
            versions: Vec::new(),
            parameter_schema: Vec::new(),
        }],
    }
}

pub fn install(
    manifest_toml: &str,
    files: &[PluginFile],
    grants: &[String],
) -> Result<InstalledPlugin, String> {
    let manifest: PluginManifest =
        toml::from_str(manifest_toml).map_err(|e| format!("manifest.toml 解析失败: {e}"))?;
    manifest.validate()?;
    if files.is_empty() {
        return Err("插件包必须至少包含入口文件".into());
    }
    let mut total = 0usize;
    let mut seen = std::collections::HashSet::new();
    for file in files {
        if !safe_relative(&file.path) {
            return Err(format!("非法文件路径：{}", file.path));
        }
        if !seen.insert(file.path.as_str()) {
            return Err(format!("重复的文件路径：{}", file.path));
        }
        let len = file.content.len();
        if len > MAX_FILE_BYTES {
            return Err(format!("文件 {} 超过单文件 512 KiB 限制", file.path));
        }
        total += len;
        if total > MAX_TOTAL_BYTES {
            return Err("插件包总大小超过 2 MiB 限制".into());
        }
    }
    let entry = files
        .iter()
        .find(|f| f.path == manifest.executable)
        .ok_or_else(|| "文件列表缺少 manifest 声明的可执行入口".to_string())?;
    if !entry.executable {
        return Err("入口文件必须标记 executable = true".into());
    }
    for grant in grants {
        if !manifest.capabilities.contains(grant) {
            return Err(format!(
                "授权能力 {grant} 未在 manifest.capabilities 中声明"
            ));
        }
        if !valid_capability(grant) {
            return Err(format!("不支持的能力授权：{grant}"));
        }
    }
    let root = plugins_root();
    let dir = root.join(&manifest.id);
    if dir.exists() {
        return Err(format!("插件 {} 已安装，请先卸载后再安装", manifest.id));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败: {e}"))?;
    let result = (|| -> Result<(), String> {
        for file in files {
            let path = dir.join(&file.path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建插件子目录失败: {e}"))?;
            }
            fs::write(&path, &file.content).map_err(|e| format!("写入插件文件失败: {e}"))?;
            let mode = if file.executable { 0o755 } else { 0o644 };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .map_err(|e| format!("设置插件文件权限失败: {e}"))?;
        }
        let canonical =
            toml::to_string(&manifest).map_err(|e| format!("序列化插件清单失败: {e}"))?;
        fs::write(dir.join("manifest.toml"), canonical)
            .map_err(|e| format!("写入插件清单失败: {e}"))?;
        fs::write(
            dir.join(".grants.json"),
            serde_json::to_string(grants).unwrap_or_else(|_| "[]".into()),
        )
        .map_err(|e| format!("写入能力授权失败: {e}"))?;
        fs::write(
            dir.join(".state.json"),
            json!({"enabled": true}).to_string(),
        )
        .map_err(|e| format!("写入插件状态失败: {e}"))?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&dir);
        return Err(err);
    }
    load_dir(&dir).ok_or_else(|| "安装完成但插件入口不可执行".to_string())
}

pub fn install_sample() -> Result<InstalledPlugin, String> {
    install(
        BUNDLED_MANIFEST,
        &[PluginFile {
            path: "run.sh".to_string(),
            content: BUNDLED_SCRIPT.to_string(),
            executable: true,
        }],
        &["notify.send".to_string()],
    )
}

pub fn uninstall(id: &str) -> Result<bool, String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("非法插件 id".into());
    }
    let dir = plugins_root().join(id);
    if !dir.is_dir() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("卸载插件失败: {e}"))?;
    Ok(true)
}

/// 通过独立子进程执行一次 JSON-RPC 风格调用（stdin 单行 JSON 请求，stdout 单行 JSON 响应）。
pub fn invoke(plugin: &InstalledPlugin, method: &str, params: Value) -> Result<Value, String> {
    if !matches!(method, "health" | "ui" | "action") {
        return Err("不支持的插件 RPC 方法".into());
    }
    check_isolated_grants(&plugin.grants)?;
    let exe = plugin.dir.join(&plugin.manifest.executable);
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    })
    .to_string();
    let mut command = Command::new(&exe);
    command
        .current_dir(&plugin.dir)
        .env("ZAAOK_GRANTED_CAPABILITIES", plugin.grants.join(","))
        .env("HOME", &plugin.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_process_isolation(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("启动插件进程失败: {e}"))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "无法写入插件标准输入".to_string())?;
        stdin
            .write_all(request.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .map_err(|e| format!("写入插件请求失败: {e}"))?;
    }
    drop(child.stdin.take());
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取插件输出".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "无法读取插件错误输出".to_string())?;
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take(MAX_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.by_ref().take(MAX_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() > INVOKE_TIMEOUT {
                    #[cfg(unix)]
                    kill_process_group(child.id());
                    #[cfg(not(unix))]
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("插件响应超时（超过 5 秒）".into());
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("等待插件进程失败: {e}")),
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    let text = String::from_utf8_lossy(&stdout);
    let line = text.lines().next().unwrap_or("").trim();
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let msg: String = detail.trim().chars().take(200).collect();
        return Err(format!("插件进程异常退出（{:?}）：{msg}", status.code()));
    }
    let response: Value =
        serde_json::from_str(line).map_err(|_| "插件返回内容不是合法 JSON".to_string())?;
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("data").cloned().unwrap_or(Value::Null))
    } else {
        let err = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("plugin_error");
        Err(format!("插件返回错误：{err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_validation_and_capability_checks() {
        let good = PluginManifest {
            id: "hello".into(),
            name: "Hello".into(),
            description: "d".into(),
            version: "1.0.0".into(),
            category: "tools".into(),
            risk: RiskLevel::Low,
            executable: "run.sh".into(),
            capabilities: vec!["notify.send".into(), "fs.read:/var/log".into()],
        };
        assert!(good.validate().is_ok());
        let mut bad = good.clone();
        bad.id = "Bad ID".into();
        assert!(bad.validate().is_err());
        let mut bad = good.clone();
        bad.executable = "../escape".into();
        assert!(bad.validate().is_err());
        let mut bad = good.clone();
        bad.capabilities = vec!["shell.root".into()];
        assert!(bad.validate().is_err());
        assert!(valid_capability("systemd.read:nginx"));
        assert!(!valid_capability("fs.read:"));
        assert!(safe_relative("bin/hello.sh"));
        assert!(!safe_relative("/etc/passwd"));
        assert!(!safe_relative("a/../../b"));
    }

    #[test]
    fn plugin_grants_require_host_isolation() {
        assert!(check_isolated_grants(&["notify.send".into(), "tasks.submit".into()]).is_ok());
        assert!(check_isolated_grants(&["fs.read:/var/log".into()]).is_err());
        assert!(check_isolated_grants(&["net.outbound".into()]).is_err());
    }

    #[test]
    fn bundled_sample_manifest_parses() {
        let m: PluginManifest = toml::from_str(BUNDLED_MANIFEST).unwrap();
        assert!(m.validate().is_ok());
        assert_eq!(m.id, "hello");
        assert_eq!(m.capabilities, vec!["notify.send"]);
    }

    #[test]
    fn install_validation_rejects_bad_inputs() {
        let f = PluginFile {
            path: "run.sh".into(),
            content: "echo hi".into(),
            executable: true,
        };
        assert!(install("bad toml", std::slice::from_ref(&f), &[]).is_err());
        let manifest = r#"
id = "testplug"
name = "Test"
version = "1.0.0"
executable = "run.sh"
capabilities = ["notify.send"]
"#;
        assert!(install(manifest, &[], &[]).is_err());
        assert!(
            install(
                manifest,
                std::slice::from_ref(&f),
                &["fs.write:/etc".into()]
            )
            .is_err()
        );
        let mut bad = f.clone();
        bad.path = "../evil.sh".into();
        assert!(install(manifest, &[bad], &[]).is_err());
        let mut noexec = f.clone();
        noexec.executable = false;
        assert!(install(manifest, &[noexec], &[]).is_err());
    }
}
