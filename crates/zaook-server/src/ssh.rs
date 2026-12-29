//! 本机 sshd 管理。只编辑主配置中的全局指令，不展开 Include 或修改 Match 块。

use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    auth::random_hex,
    error::AppError,
    files::{Directory, StagedFile},
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ssh", get(list))
        .route("/ssh/settings", put(update))
        .route("/ssh/keys", post(add))
        .route("/ssh/keys/{index}", delete(remove))
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn invalid(code: &'static str, message: &'static str) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误，请检查字段及数值范围")
}

struct Paths {
    config: PathBuf,
    keys: PathBuf,
    sshd: PathBuf,
    systemctl: PathBuf,
    keygen: PathBuf,
}

fn executable(bin: &Path) -> bool {
    let check = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if bin.components().count() > 1 {
        check(bin)
    } else {
        env::var_os("PATH")
            .is_some_and(|dirs| env::split_paths(&dirs).any(|dir| check(&dir.join(bin))))
    }
}

impl Paths {
    fn from_env() -> Self {
        let path = |key: &str, default: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| default.into())
        };
        Self {
            config: path("ZAOOK_SSHD_CONFIG", "/etc/ssh/sshd_config"),
            keys: path("ZAOOK_SSH_AUTH_KEYS", "/root/.ssh/authorized_keys"),
            sshd: env::var_os("ZAOOK_SSHD_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    if executable(Path::new("sshd")) {
                        "sshd".into()
                    } else {
                        "/usr/sbin/sshd".into()
                    }
                }),
            systemctl: path("ZAOOK_SYSTEMCTL_BIN", "systemctl"),
            keygen: path("ZAOOK_SSH_KEYGEN_BIN", "ssh-keygen"),
        }
    }
}

// 命令只返回单行状态或指纹；丢弃可能包含配置内容的 stderr。超时后终止并回收子进程。
fn run(cmd: &mut Command) -> io::Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut attempts = 0;
    let mut child = loop {
        match cmd.spawn() {
            Ok(child) => break child,
            // 并发 fork 可能短暂继承刚写入的脚本句柄。
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempts < 10 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(e),
        }
    };
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() >= Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output()
}

#[derive(Serialize)]
struct Service {
    name: &'static str,
    active: bool,
    state: String,
    available: bool,
}

fn service(bin: &Path) -> Service {
    let mut result = Service {
        name: "ssh",
        active: false,
        state: String::new(),
        available: false,
    };
    for name in ["ssh", "sshd"] {
        let Ok(output) = run(Command::new(bin).args(["is-active", name])) else {
            break;
        };
        let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let available = output.status.code() != Some(4)
            && !matches!(state.as_str(), "" | "unknown" | "not-found");
        let active = available && state == "active";
        if active || !result.available {
            result = Service {
                name,
                active,
                state,
                available,
            };
        }
        if active {
            break;
        }
    }
    result
}

pub(crate) fn health() -> Option<String> {
    let paths = Paths::from_env();
    let status = service(&paths.systemctl);
    if status.available {
        Some(format!("{}: {}", status.name, status.state))
    } else if executable(&paths.sshd) {
        Some("已检测到 sshd，无法获取服务状态".into())
    } else {
        None
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) port: u16,
    pub(crate) permit_root_login: String,
    pub(crate) password_authentication: String,
    pubkey_authentication: String,
    pub(crate) permit_empty_passwords: String,
    max_auth_tries: u32,
    x11_forwarding: String,
}

pub(crate) fn current_settings() -> io::Result<Settings> {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    Ok(Settings::parse(
        &read_optional(&Paths::from_env().config)?.0,
    ))
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: 22,
            permit_root_login: "prohibit-password".into(),
            password_authentication: "yes".into(),
            pubkey_authentication: "yes".into(),
            permit_empty_passwords: "no".into(),
            max_auth_tries: 6,
            x11_forwarding: "no".into(),
        }
    }
}

fn directive(line: &str) -> (&str, &str) {
    let text = line.split('#').next().unwrap_or_default().trim();
    let (key, rest) = text.split_at(text.find([' ', '\t', '=']).unwrap_or(text.len()));
    let value = rest.trim_start().trim_start_matches('=').trim_start();
    (key, value.trim_matches('"'))
}

impl Settings {
    fn validate(&self) -> Result<(), AppError> {
        if self.port == 0 {
            return Err(invalid("invalid_port", "SSH 端口必须为 1–65535"));
        }
        if !(1..=100).contains(&self.max_auth_tries) {
            return Err(invalid(
                "invalid_max_auth_tries",
                "最大认证次数必须为 1–100",
            ));
        }
        if !matches!(
            self.permit_root_login.as_str(),
            "yes" | "no" | "prohibit-password" | "forced-commands-only"
        ) {
            return Err(invalid(
                "invalid_permit_root_login",
                "不支持的 root 登录策略",
            ));
        }
        if [
            &self.password_authentication,
            &self.pubkey_authentication,
            &self.permit_empty_passwords,
            &self.x11_forwarding,
        ]
        .iter()
        .any(|value| !matches!(value.as_str(), "yes" | "no"))
        {
            return Err(invalid("invalid_ssh_option", "SSH 开关仅支持 yes 或 no"));
        }
        Ok(())
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let (name, value) = directive(line);
            match name.to_ascii_lowercase().as_str() {
                "match" => break,
                "port" => {
                    if let Ok(port) = value.parse() {
                        settings.port = port;
                    }
                }
                "permitrootlogin" => {
                    settings.permit_root_login = if value.eq_ignore_ascii_case("without-password") {
                        "prohibit-password".into()
                    } else {
                        value.to_ascii_lowercase()
                    };
                }
                "passwordauthentication" => {
                    settings.password_authentication = value.to_ascii_lowercase()
                }
                "pubkeyauthentication" => {
                    settings.pubkey_authentication = value.to_ascii_lowercase()
                }
                "permitemptypasswords" => {
                    settings.permit_empty_passwords = value.to_ascii_lowercase()
                }
                "maxauthtries" => {
                    if let Ok(count) = value.parse() {
                        settings.max_auth_tries = count;
                    }
                }
                "x11forwarding" => settings.x11_forwarding = value.to_ascii_lowercase(),
                _ => {}
            }
        }
        settings
    }

    fn rewrite(&self, text: &str) -> String {
        let port = self.port.to_string();
        let tries = self.max_auth_tries.to_string();
        let fields: [(&str, &str); 7] = [
            ("Port", port.as_str()),
            ("PermitRootLogin", &self.permit_root_login),
            ("PasswordAuthentication", &self.password_authentication),
            ("PubkeyAuthentication", &self.pubkey_authentication),
            ("PermitEmptyPasswords", &self.permit_empty_passwords),
            ("MaxAuthTries", &tries),
            ("X11Forwarding", &self.x11_forwarding),
        ];
        let mut seen = [false; 7];
        let mut out = String::with_capacity(text.len() + 160);
        let mut rest = text;
        for line in text.split_inclusive('\n') {
            let (name, _) = directive(line);
            if name.eq_ignore_ascii_case("Match") {
                break;
            }
            rest = &rest[line.len()..];
            let Some(i) = fields
                .iter()
                .position(|(key, _)| key.eq_ignore_ascii_case(name))
            else {
                out.push_str(line);
                continue;
            };
            let suffix = line.trim_end_matches(['\r', '\n']);
            let content = suffix.split('#').next().unwrap_or_default().trim_end();
            let indent = &line[..line.len() - line.trim_start().len()];
            if !seen[i] {
                out.push_str(indent);
                out.push_str(fields[i].0);
                out.push(' ');
                out.push_str(fields[i].1);
                out.push_str(&line[content.len()..]);
                seen[i] = true;
            } else if let Some(comment) = line.find('#') {
                out.push_str(indent);
                out.push_str(&line[comment..]);
            }
        }
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        for ((key, value), present) in fields.into_iter().zip(seen) {
            if !present {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push_str(newline);
                }
                out.push_str(key);
                out.push(' ');
                out.push_str(value);
                out.push_str(newline);
            }
        }
        out.push_str(rest);
        out
    }

    // 用字段名作值而非 JSON 键，避免通用审计脱敏把密码认证开关的变化也隐藏。
    fn changes(&self, old: &Self) -> Value {
        let before = json!(old);
        let after = json!(self);
        let changes: Vec<_> = after
            .as_object()
            .unwrap()
            .iter()
            .filter(|(name, value)| before[name] != **value)
            .map(|(name, value)| json!({"field": name, "old": before[name], "new": value}))
            .collect();
        json!({"changes": changes})
    }
}

// 配置读写与校验/回滚共用一把锁，读者不会看到尚未验证的配置。
static CONFIG_LOCK: Mutex<()> = Mutex::new(());
static KEYS_LOCK: Mutex<()> = Mutex::new(());

fn read_file(path: &Path) -> io::Result<(String, u32)> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok((text, meta.permissions().mode() & 0o777))
}

fn read_optional(path: &Path) -> io::Result<(String, u32)> {
    match read_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((String::new(), 0o600)),
        result => result,
    }
}

fn replace(path: &Path, contents: &str, mode: u32) -> Result<(), AppError> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let dir = Directory::open(parent)?;
    let (staged, mut file) = StagedFile::new(dir, &format!(".zaook-{}", random_hex(16)))?;
    file.write_all(contents.as_bytes())?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    staged.commit(name, true)
}

/// 成功响应 {reload_ok, message}。仅重载失败时仍保留已通过 sshd 校验的配置。
fn apply_settings(
    paths: &Paths,
    settings: Settings,
    detail: &mut Value,
) -> Result<Value, AppError> {
    settings.validate()?;
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let (old, mode) = read_file(&paths.config).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            invalid(
                "ssh_config_missing",
                "找不到 sshd 配置文件，请检查 OpenSSH Server 安装与配置路径",
            )
        } else {
            err.into()
        }
    })?;
    *detail = settings.changes(&Settings::parse(&old));
    let mut backup = paths.config.as_os_str().to_owned();
    backup.push(".zaook.bak");
    replace(Path::new(&backup), &old, mode)?;
    replace(&paths.config, &settings.rewrite(&old), mode)?;
    if !run(Command::new(&paths.sshd)
        .args(["-t", "-f"])
        .arg(&paths.config))
    .is_ok_and(|o| o.status.success())
    {
        replace(&paths.config, &old, mode).map_err(|_| {
            AppError::api(
                StatusCode::INTERNAL_SERVER_ERROR,
                "ssh_rollback_failed",
                "SSH 配置校验及回滚失败，请立即检查 .zaook.bak 备份",
            )
        })?;
        return Err(invalid(
            "ssh_config_invalid",
            "sshd 配置校验失败，已恢复原配置，请检查配置和 sshd 安装",
        ));
    }
    let reload_ok = ["ssh", "sshd"].iter().any(|unit| {
        run(Command::new(&paths.systemctl).args(["reload", unit])).is_ok_and(|o| o.status.success())
    });
    Ok(json!({
        "reload_ok": reload_ok,
        "message": if reload_ok { "SSH 配置已保存并重载" } else { "配置已保存，但服务重载失败，请手动重载 SSH 服务" }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyInput {
    key: String,
}

#[derive(Serialize, Debug)]
struct Key {
    /// authorized_keys 中从 0 开始的物理行号，包括被跳过的空白与注释行。删除也使用此行号。
    index: usize,
    key_type: String,
    bits: Option<u32>,
    fingerprint: String,
    comment: String,
}

fn key_fields(line: &str) -> Option<(&str, &str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (kind, rest) = line.split_once(char::is_whitespace)?;
    let rest = rest.trim_start();
    let (body, comment) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    Some((kind, body, comment.trim_start()))
}

fn key_type(kind: &str) -> bool {
    ["ssh-", "ecdsa-", "sk-ssh-", "sk-ecdsa-"]
        .iter()
        .any(|p| kind.starts_with(p) && kind.len() > p.len())
        && kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-@._+".contains(&b))
}

fn validate_key(line: &str) -> Result<&str, AppError> {
    let error = || {
        invalid(
            "invalid_ssh_key",
            "请提供不超过 4096 字节的单行 SSH 公钥（类型、Base64 主体和可选备注）",
        )
    };
    if line.len() > 4096
        || line.starts_with(char::is_whitespace)
        || line.chars().any(char::is_control)
    {
        return Err(error());
    }
    let (kind, body, _) = key_fields(line).ok_or_else(error)?;
    let engine = if body.ends_with('=') {
        &STANDARD
    } else {
        &STANDARD_NO_PAD
    };
    if !key_type(kind) || body.is_empty() || engine.decode_slice(body, &mut [0; 3072]).is_err() {
        return Err(error());
    }
    Ok(body.trim_end_matches('='))
}

// 已有密钥可能带有 from=、command= 等选项。即使备注不同，也不能重复添加成无限制公钥。
fn duplicate(line: &str, body: &str) -> bool {
    let Some((kind, data, _)) = key_fields(line) else {
        return false;
    };
    if key_type(kind) {
        return data.trim_end_matches('=') == body;
    }
    let mut quoted = false;
    let mut escaped = false;
    let rest = line.trim_start().split_once(|c: char| {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if !quoted && c.is_ascii_whitespace() {
            return true;
        }
        false
    });
    rest.and_then(|(_, rest)| key_fields(rest))
        .is_some_and(|(kind, data, _)| key_type(kind) && data.trim_end_matches('=') == body)
}

fn add_key(paths: &Paths, key: &str) -> Result<Value, AppError> {
    let body = validate_key(key)?;
    let _guard = KEYS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let parent = paths
        .keys
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let (mut text, mode) = read_optional(&paths.keys)?;
    if text.lines().any(|line| duplicate(line, body)) {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "ssh_key_exists",
            "此公钥已存在",
        ));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(key);
    text.push('\n');
    replace(&paths.keys, &text, mode & 0o644)?;
    Ok(json!({"ok": true}))
}

fn remove_key(paths: &Paths, index: usize) -> Result<Value, AppError> {
    let _guard = KEYS_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let (mut text, mode) = read_optional(&paths.keys)?;
    let mut start = 0;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if n == index && key_fields(line).is_some() {
            text.replace_range(start..start + line.len(), "");
            replace(&paths.keys, &text, mode)?;
            return Ok(json!({"ok": true}));
        }
        start += line.len();
    }
    Err(AppError::api(
        StatusCode::NOT_FOUND,
        "ssh_key_not_found",
        "授权公钥不存在",
    ))
}

fn fingerprint(bin: &Path, line: &str) -> Result<Option<(u32, String)>, AppError> {
    let temp = env::temp_dir();
    let name = format!(".zaook-key-{}", random_hex(16));
    let (_cleanup, mut file) = StagedFile::new(Directory::open(&temp)?, &name)?;
    writeln!(file, "{line}")?;
    drop(file);
    let output = run(Command::new(bin).arg("-lf").arg(temp.join(name)))?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut fields = stdout.split_ascii_whitespace();
    let bits = fields.next().and_then(|n| n.parse().ok());
    Ok(bits.zip(fields.next().map(str::to_owned)))
}

fn list_keys(paths: &Paths) -> Result<Vec<Key>, AppError> {
    let (text, _) = read_optional(&paths.keys)?;
    let mut keys = Vec::new();
    let mut probe = true;
    for (index, line) in text.lines().enumerate() {
        let Some((kind, _, comment)) = key_fields(line) else {
            continue;
        };
        let mut key = Key {
            index,
            key_type: kind.to_owned(),
            bits: None,
            fingerprint: String::new(),
            comment: comment.to_owned(),
        };
        if probe {
            match fingerprint(&paths.keygen, line) {
                Ok(Some((bits, fingerprint))) => {
                    key.bits = Some(bits);
                    key.fingerprint = fingerprint;
                }
                Ok(None) => {}
                // 命令不可用或超时，避免后续每一行重复等待。
                Err(_) => probe = false,
            }
        }
        keys.push(key);
    }
    Ok(keys)
}

#[derive(Serialize)]
struct Overview {
    available: bool,
    service: Service,
    config_path: PathBuf,
    keys_path: PathBuf,
    settings: Settings,
    keys: Vec<Key>,
}

fn overview(paths: Paths) -> Result<Overview, AppError> {
    let settings = {
        let _guard = CONFIG_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        Settings::parse(&read_optional(&paths.config)?.0)
    };
    let service = service(&paths.systemctl);
    let keys = list_keys(&paths)?;
    Ok(Overview {
        available: service.available,
        service,
        config_path: paths.config,
        keys_path: paths.keys,
        settings,
        keys,
    })
}

async fn list(_access: FileAccess) -> Reply<Overview> {
    let data = tokio::task::spawn_blocking(|| overview(Paths::from_env()))
        .await
        .map_err(|e| AppError::Internal(format!("ssh.list: {e}")))??;
    Ok(Json(ApiResponse { data }))
}

async fn mutate(
    access: FileAccess,
    action: &'static str,
    target: &'static str,
    mut detail: Value,
    job: impl FnOnce(&Paths, &mut Value) -> Result<Value, AppError> + Send + 'static,
) -> Reply {
    let started = Instant::now();
    let (detail, result) = tokio::task::spawn_blocking(move || {
        let result = job(&Paths::from_env(), &mut detail);
        (detail, result)
    })
    .await
    .map_err(|e| AppError::Internal(format!("{action}: {e}")))?;
    let data = access
        .audited(action, target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update(access: FileAccess, payload: Result<Json<Settings>, JsonRejection>) -> Reply {
    mutate(
        access,
        "ssh.settings.update",
        "sshd_config",
        json!({}),
        move |paths, detail| {
            let Json(settings) = payload.map_err(bad_request)?;
            apply_settings(paths, settings, detail)
        },
    )
    .await
}

async fn add(access: FileAccess, payload: Result<Json<KeyInput>, JsonRejection>) -> Reply {
    mutate(
        access,
        "ssh.key.add",
        "authorized_keys",
        json!({}),
        move |paths, _| {
            let Json(input) = payload.map_err(bad_request)?;
            add_key(paths, &input.key)
        },
    )
    .await
}

async fn remove(access: FileAccess, AxumPath(index): AxumPath<usize>) -> Reply {
    mutate(
        access,
        "ssh.key.remove",
        "authorized_keys",
        json!({"index":index}),
        move |paths, _| remove_key(paths, index),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        dir: PathBuf,
        paths: Paths,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = env::temp_dir().join(format!("zaook-ssh-{}", random_hex(12)));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let paths = Paths {
                config: dir.join("sshd config"),
                keys: dir.join(".ssh/authorized_keys"),
                sshd: dir.join("sshd"),
                systemctl: dir.join("systemctl"),
                keygen: dir.join("ssh-keygen"),
            };
            Self { dir, paths }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn defaults_and_last_global_value_ignore_comments_and_match_blocks() {
        assert_eq!(
            Settings::parse("# Port 33\n\nMatch all\nPort 555"),
            Settings::default()
        );
        let s = Settings::parse(
            "  Port 1234\npoRT=2222 # ssh\nPermitRootLogin yes\nPasswordAuthentication no\n\
             PubkeyAuthentication NO\nPermitEmptyPasswords yes\nMaxAuthTries 8\nX11Forwarding yes\n\
             mAtCh User bob\nPort 3333\nPermitRootLogin no\nPasswordAuthentication yes\n",
        );
        assert_eq!(
            json!(s),
            json!({
                "port":2222, "permit_root_login":"yes", "password_authentication":"no",
                "pubkey_authentication":"no", "permit_empty_passwords":"yes", "max_auth_tries":8, "x11_forwarding":"yes"
            })
        );
    }

    #[test]
    fn rewrite_keeps_comments_blank_lines_other_directives_and_match_verbatim() {
        let tail = "Match User user\r\n  Port 999\r\nMatch all\r\n  PasswordAuthentication no";
        let input = format!(
            "# header\r\n  pORT 2222  # keep\r\n\r\nUsePAM yes\r\nPort 3333 # extra\r\n{tail}"
        );
        let s = Settings::default();
        let out = s.rewrite(&input);
        assert!(out.starts_with("# header\r\n  Port 22  # keep\r\n\r\nUsePAM yes\r\n# extra\r\nPermitRootLogin prohibit-password\r\n"));
        assert!(out.ends_with(&format!("X11Forwarding no\r\n{tail}")));
        assert_eq!(out.matches("Port ").count(), 2);
        assert_eq!(Settings::parse(&out), s);
        assert_eq!(s.rewrite(&out), out);
        assert!(s.rewrite("UsePAM yes").starts_with("UsePAM yes\nPort 22\n"));
        assert!(
            s.rewrite("")
                .ends_with("MaxAuthTries 6\nX11Forwarding no\n")
        );
    }

    #[test]
    fn settings_reject_wrong_types_ranges_and_unsupported_values() {
        for (field, value) in [
            ("port", json!(0)),
            ("port", json!(65536)),
            ("port", json!(-1)),
            ("max_auth_tries", json!(0)),
            ("max_auth_tries", json!(101)),
            ("permit_root_login", json!("without-password")),
            ("permit_root_login", json!("yes\nPort 1234")),
            ("password_authentication", json!(true)),
            ("password_authentication", json!("on")),
            ("pubkey_authentication", json!("YES")),
            ("permit_empty_passwords", json!("1")),
            ("x11_forwarding", json!("true")),
            ("unexpected", json!("no")),
        ] {
            let mut input = json!(Settings::default());
            input[field] = value;
            if let Ok(settings) = serde_json::from_value::<Settings>(input) {
                assert_eq!(
                    settings.validate().unwrap_err().status(),
                    StatusCode::BAD_REQUEST
                );
            }
        }
        for policy in ["yes", "no", "prohibit-password", "forced-commands-only"] {
            for (port, max_auth_tries) in [(1, 1), (65535, 100)] {
                Settings {
                    port,
                    max_auth_tries,
                    permit_root_login: policy.into(),
                    ..Settings::default()
                }
                .validate()
                .unwrap();
            }
        }
    }

    #[test]
    fn service_skips_missing_units_and_distinguishes_inactive_from_unavailable() {
        let fixture = Fixture::new();
        let bin = &fixture.paths.systemctl;
        assert!(!service(bin).available);
        script(
            bin,
            r#"[ "$1" = is-active ] || exit 1
if [ "$2" = ssh ]; then echo unknown; exit 4; fi
echo active"#,
        );
        let s = service(bin);
        assert!(s.available && s.active);
        assert_eq!((s.name, s.state.as_str()), ("sshd", "active"));
        script(
            bin,
            r#"if [ "$2" = ssh ]; then echo inactive; exit 3; fi
echo unknown; exit 4"#,
        );
        let s = service(bin);
        assert!(s.available && !s.active);
        assert_eq!((s.name, s.state.as_str()), ("ssh", "inactive"));
        script(bin, "echo unknown; exit 4");
        assert!(!service(bin).available);
    }

    #[test]
    fn validation_failure_rolls_back_verbatim_and_never_reloads_or_leaks_stderr() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        let original = "Port 2222\n# private text\n";
        fs::write(&p.config, original).unwrap();
        fs::set_permissions(&p.config, fs::Permissions::from_mode(0o600)).unwrap();
        script(&p.sshd, r#"cat "$3" >&2; exit 1"#);
        script(&p.systemctl, r#"touch "$0.called""#);
        let err = apply_settings(p, Settings::default(), &mut json!({})).unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert!(!err.public_message().contains("private text"));
        for path in [&p.config, &fixture.dir.join("sshd config.zaook.bak")] {
            assert_eq!(fs::read_to_string(path).unwrap(), original);
            assert_eq!(mode(path), 0o600);
        }
        assert!(!fixture.dir.join("systemctl.called").exists());
    }

    #[test]
    fn validation_argv_reload_fallback_and_failed_reload_keep_checked_file() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        fs::write(&p.config, "Port 2222\n").unwrap();
        fs::set_permissions(&p.config, fs::Permissions::from_mode(0o644)).unwrap();
        script(
            &p.sshd,
            r#"[ "$#" = 3 ] && [ "$1" = -t ] && [ "$2" = -f ] && grep -q '^Port 22$' "$3""#,
        );
        script(
            &p.systemctl,
            r#"echo "$*" >> "$0.log"
[ "$*" = 'reload sshd' ]"#,
        );
        let mut detail = json!({});
        let response = apply_settings(p, Settings::default(), &mut detail).unwrap();
        assert_eq!(response["reload_ok"], true);
        assert_eq!(
            detail["changes"],
            json!([{"field":"port","old":2222,"new":22}])
        );
        assert_eq!(
            fs::read_to_string(fixture.dir.join("systemctl.log")).unwrap(),
            "reload ssh\nreload sshd\n"
        );
        let backup = fixture.dir.join("sshd config.zaook.bak");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "Port 2222\n");
        assert_eq!(mode(&backup), 0o644);
        assert_eq!(mode(&p.config), 0o644);
        script(&p.systemctl, "exit 1");
        let changed = Settings {
            max_auth_tries: 4,
            ..Settings::default()
        };
        let response = apply_settings(p, changed, &mut detail).unwrap();
        assert_eq!(response["reload_ok"], false);
        assert!(response["message"].as_str().unwrap().contains("重载失败"));
        assert!(
            fs::read_to_string(&p.config)
                .unwrap()
                .contains("MaxAuthTries 4\n")
        );
    }

    #[test]
    fn keys_reject_control_characters_invalid_types_or_base64_and_oversize() {
        for key in [
            "",
            " ssh-rsa YQ==",
            "ssh- YQ==",
            "ssh-rsa",
            "ssh-rsa ###",
            "rsa YQ==",
            "ssh-ed25519 YQ==\n",
            "ssh-ed25519 YQ==\rX",
            "ssh-rsa YQ==\0",
            "ssh-rsa YQ==\tcomment",
            "ssh-rsa YQ== \u{7f}",
            "ssh-rsa YQ== \u{85}",
            "ssh-rsa YQ== Y\nssh-rsa Yg==",
            "ssh-rsa a=b=",
        ] {
            assert_eq!(
                validate_key(key).unwrap_err().status(),
                StatusCode::BAD_REQUEST,
                "{key:?}"
            );
        }
        for key in [
            "ssh-ed25519 YQ==",
            "ecdsa-sha2-nistp256 YQ",
            "sk-ssh-ed25519@openssh.com YQ== comment",
            "sk-ecdsa-sha2-nistp256@openssh.com YQ==",
        ] {
            assert_eq!(validate_key(key).unwrap(), "YQ");
        }
        let mut key = "ssh-rsa YQ== ".to_string();
        key.push_str(&"a".repeat(4096 - key.len()));
        assert!(validate_key(&key).is_ok());
        key.push('x');
        assert!(validate_key(&key).is_err());
    }

    #[test]
    fn keys_create_private_files_deduplicate_and_remove_by_physical_line() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        assert!(list_keys(p).unwrap().is_empty());
        assert_eq!(
            remove_key(p, 0).unwrap_err().status(),
            StatusCode::NOT_FOUND
        );
        add_key(p, "ssh-ed25519 YQ== demo").unwrap();
        assert_eq!(mode(p.keys.parent().unwrap()), 0o700);
        assert_eq!(mode(&p.keys), 0o600);
        assert_eq!(
            add_key(p, "ssh-ed25519 YQ new comment")
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );
        let original = "# note\r\n\r\nssh-rsa Yg== no fingerprint";
        fs::write(&p.keys, original).unwrap();
        fs::set_permissions(&p.keys, fs::Permissions::from_mode(0o666)).unwrap();
        add_key(p, "ssh-ed25519 YQ==").unwrap();
        assert_eq!(mode(&p.keys), 0o644);
        let keys = list_keys(p).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].index, 2);
        assert_eq!(keys[0].comment, "no fingerprint");
        assert_eq!(keys[1].index, 3);
        assert_eq!(keys[1].comment, "");
        assert_eq!(keys[0].fingerprint, "");
        for index in [0, 1, 4, usize::MAX] {
            assert_eq!(
                remove_key(p, index).unwrap_err().status(),
                StatusCode::NOT_FOUND
            );
        }
        remove_key(p, 3).unwrap();
        assert_eq!(
            fs::read_to_string(&p.keys).unwrap(),
            format!("{original}\n")
        );
        assert_eq!(mode(&p.keys), 0o644);
        assert!(duplicate(
            r#"command="echo hi",no-pty ssh-ed25519 YQ== note"#,
            "YQ"
        ));
    }

    #[test]
    fn fingerprint_uses_one_temporary_line_and_bad_output_is_optional() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        add_key(p, "ssh-rsa YQ== alice").unwrap();
        add_key(p, "ssh-rsa Yg== bob").unwrap();
        script(
            &p.keygen,
            r#"[ "$#" = 2 ] && [ "$1" = -lf ] || exit 1
echo "$2" >> "$0.paths"
if [ "$(cat "$2")" = 'ssh-rsa YQ== alice' ]; then echo '3072 SHA256:abc alice (RSA)'; else echo malformed; fi"#,
        );
        let keys = list_keys(p).unwrap();
        assert_eq!(keys[0].bits, Some(3072));
        assert_eq!(keys[0].fingerprint, "SHA256:abc");
        assert_eq!(keys[1].bits, None);
        assert_eq!(keys[1].fingerprint, "");
        for path in fs::read_to_string(fixture.dir.join("ssh-keygen.paths"))
            .unwrap()
            .lines()
        {
            assert!(!Path::new(path).exists());
        }
    }

    #[test]
    fn fingerprint_timeout_does_not_block_remaining_keys() {
        let fixture = Fixture::new();
        let p = &fixture.paths;
        add_key(p, "ssh-rsa YQ==").unwrap();
        add_key(p, "ssh-rsa Yg==").unwrap();
        script(&p.keygen, r#"echo "$2" >> "$0.paths"; exec sleep 20"#);
        let keys = list_keys(p).unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|key| key.fingerprint.is_empty()));
        let path = fs::read_to_string(fixture.dir.join("ssh-keygen.paths")).unwrap();
        assert_eq!(path.lines().count(), 1);
        assert!(!Path::new(path.trim()).exists());
    }
}
