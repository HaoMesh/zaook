//! OMP CLI 适配器：固定 argv、无 shell 地调用可配置的 omp 可执行文件。
//! Windows `omp.exe` 使用 `wslpath -w` 转换 worktree 路径；Linux omp 使用 Linux cwd。
//! 解析 `--mode=json` NDJSON 与纯文本输出，支持会话 ID、超时与 kill 中断。

use std::{env, ffi::OsStr, path::Path, time::Duration};

use serde_json::Value;

use crate::agents::{
    AgentError,
    adapter::{
        AdapterCapabilities, AgentAdapter, AgentEvent, AgentHandle, AgentLaunchSpec, AgentTurn,
        HarnessProbe, Usage, extract_text, find_executable, kill_child, parse_json_line,
        probe_command, run_cli,
    },
    worktree::{run_argv, validate_repo_root},
};

const OMP_ENV: &str = "ZAOOK_OMP_BIN";

pub const OMP_BIN: &str = "omp";

fn configured_binary(configured: Option<&OsStr>, path: &OsStr) -> String {
    if let Some(value) = configured {
        // 显式配置错误不能回退到 PATH 中的其他程序。
        return value.to_str().unwrap_or_default().to_owned();
    }
    find_executable(path, OMP_BIN)
        .or_else(|| find_executable(path, "omp.exe"))
        .unwrap_or_else(|| OMP_BIN.into())
}

fn wslpath_binary() -> Result<String, AgentError> {
    find_executable(&env::var_os("PATH").unwrap_or_default(), "wslpath")
        .ok_or_else(|| AgentError::Unavailable("Windows omp requires wslpath in PATH".into()))
}

fn is_windows_binary(binary: &Path) -> bool {
    binary
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

#[derive(Debug, Clone)]
pub struct OmpAdapter {
    binary: String,
}

impl Default for OmpAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl OmpAdapter {
    pub fn new() -> Self {
        Self {
            binary: configured_binary(
                env::var_os(OMP_ENV).as_deref(),
                &env::var_os("PATH").unwrap_or_default(),
            ),
        }
    }

    fn executable(&self) -> Result<&str, AgentError> {
        if !Path::new(&self.binary).is_absolute() {
            return Err(AgentError::Unavailable(format!(
                "omp not found in PATH or invalid {OMP_ENV}; set {OMP_ENV} to an absolute path"
            )));
        }
        Ok(&self.binary)
    }

    async fn cwd(&self, path: &Path) -> Result<String, AgentError> {
        if is_windows_binary(Path::new(self.executable()?)) {
            windows_path(path).await
        } else {
            validated_cwd(path)
        }
    }

    /// 构造固定 argv；prompt 作为最后一个位置参数，不经 shell。
    pub fn build_argv(
        model: &str,
        cwd: &str,
        native_session_id: Option<&str>,
        prompt: &str,
    ) -> Vec<String> {
        Self::new().argv(model, cwd, native_session_id, prompt)
    }

    fn argv(
        &self,
        model: &str,
        cwd: &str,
        native_session_id: Option<&str>,
        prompt: &str,
    ) -> Vec<String> {
        // omp 的 `-p` 是布尔开关，提示词必须作为独立位置参数；
        // 以 `@` 开头的位置参数会被 omp 当作文件路径，需要中和。
        let safe_prompt = if prompt.trim_start().starts_with('@') {
            format!("请处理：{}", prompt.trim())
        } else {
            prompt.to_string()
        };
        let mut argv = vec![self.binary.clone(), "-p".into(), "--mode=json".into()];
        if !model.trim().is_empty() {
            argv.extend(["--model".into(), model.trim().to_owned()]);
        }
        argv.extend(["--cwd".into(), cwd.to_string()]);
        if let Some(id) = native_session_id
            && !id.is_empty()
        {
            argv.push(format!("--session-id={id}"));
        }
        argv.push(safe_prompt);
        argv
    }

    /// 为成员生成稳定的小写 UUID 会话 ID（omp `--session-id` 要求 UUID 格式）。
    pub fn session_id(member_id: i64) -> String {
        format!("00000000-0000-4000-8000-{member_id:012x}")
    }
}

fn validated_cwd(path: &Path) -> Result<String, AgentError> {
    let invalid = || AgentError::Validation("invalid worktree cwd".into());
    let text = path.to_str().ok_or_else(invalid)?;
    if text.chars().any(char::is_control) || text.contains('\\') {
        return Err(invalid());
    }
    validate_repo_root(text)?
        .into_os_string()
        .into_string()
        .map_err(|_| invalid())
}

/// 用 `wslpath -w` 将 WSL Linux 路径转换为 Windows 路径，并校验结果。
pub async fn windows_path(linux_path: &Path) -> Result<String, AgentError> {
    let text = validated_cwd(linux_path)?;
    let converter = wslpath_binary()?;
    let out = run_argv(
        Path::new("/"),
        &[&converter, "-w", &text],
        None,
        Duration::from_secs(10),
    )
    .await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("wslpath -w: {}", out.combined())));
    }
    normalize_windows_path(&out.stdout)
}

fn normalize_windows_path(output: &str) -> Result<String, AgentError> {
    let win = output
        .strip_suffix("\r\n")
        .or_else(|| output.strip_suffix('\n'))
        .unwrap_or(output);
    let invalid = || AgentError::Io(format!("unexpected Windows path from wslpath: `{win}`"));
    let tail = if let Some(unc) = win
        .strip_prefix(r"\\wsl.localhost\")
        .or_else(|| win.strip_prefix(r"\\wsl$\"))
    {
        // UNC 至少包含发行版名与工作目录。
        if !unc.contains('\\') {
            return Err(invalid());
        }
        unc
    } else if matches!(win.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]) {
        &win[3..]
    } else {
        return Err(invalid());
    };
    if tail.split('\\').any(|part| {
        part.is_empty()
            || part.ends_with(['.', ' '])
            || part.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
            || part.chars().any(char::is_control)
    }) {
        return Err(invalid());
    }
    // WSL -> Win32 参数传递会吞掉 UNC 的前导反斜杠；统一转成正斜杠，
    // Windows/Node 的 chdir 同时接受 `//wsl.localhost/...` 与 `C:/...`。
    Ok(win.replace('\\', "/"))
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for next in chars.by_ref() {
                if next == 'm' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// 解析 omp `--mode=json` 的 NDJSON 事件及纯文本回退输出。
pub fn consume_line(line: &str, turn: &mut AgentTurn, usage: &mut Usage) {
    let clean = strip_ansi(line);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(v) = parse_json_line(trimmed) {
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("event");
        // omp `--mode=json` 的 usage 使用 input/output 键；同时兼容标准键名。
        if let Some(u) = v.get("usage").or_else(|| v.get("token_usage")) {
            let get = |key: &str| u.get(key).and_then(Value::as_i64).unwrap_or(0);
            usage.input_tokens = usage
                .input_tokens
                .max(get("input_tokens").max(get("input")));
            usage.output_tokens = usage
                .output_tokens
                .max(get("output_tokens").max(get("output")));
        }
        if kind == "message_end" {
            // 只包含 assistant 的完整消息，避免把 user 回显与 message_update 增量重复计入。
            if let Some(msg) = v.get("message")
                && msg.get("role").and_then(Value::as_str) == Some("assistant")
                && let Some(text) = extract_text(&v)
            {
                append_text(turn, "text", &text);
            }
            return;
        }
        if kind == "message_update" || kind == "session" {
            return;
        }
        if kind == "message_start" || kind == "turn_end" {
            if let Some(msg) = v.get("errorMessage").and_then(Value::as_str) {
                append_text(turn, "error", msg);
            }
            return;
        }
        if let Some(text) = extract_text(&v) {
            append_text(turn, kind, &text);
        } else if let Some(text) = v.get("result").and_then(Value::as_str)
            && !text.is_empty()
            && turn.text.is_empty()
        {
            turn.text = text.to_string();
        } else if let Some(text) = v.get("message").and_then(|m| m.as_str()) {
            append_text(turn, kind, text);
        } else if kind == "error" {
            let msg = v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("omp error");
            append_text(turn, "error", msg);
        }
        return;
    }
    // 纯文本回退：忽略日志前缀行。
    if trimmed.starts_with('{') || trimmed.starts_with("[DEBUG") || trimmed.starts_with("[INFO") {
        return;
    }
    append_text(turn, "text", trimmed);
}

fn append_text(turn: &mut AgentTurn, kind: &str, text: &str) {
    if !turn.text.is_empty() {
        turn.text.push('\n');
    }
    turn.text.push_str(text);
    turn.events.push(AgentEvent {
        kind: kind.to_string(),
        text: text.to_string(),
    });
}

async fn probe_version(binary: &str) -> Result<String, String> {
    probe_command(&[binary, "--version"]).await
}

impl AgentAdapter for OmpAdapter {
    fn harness_id(&self) -> &'static str {
        "omp"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            stream: true,
            interrupt: true,
            session_resume: true,
            handoff: true,
        }
    }

    async fn probe(&self) -> HarnessProbe {
        let version = match self.executable() {
            Ok(binary) if is_windows_binary(Path::new(binary)) && wslpath_binary().is_err() => None,
            Ok(binary) => probe_version(binary).await.ok(),
            Err(_) => None,
        };
        let Some(version) = version else {
            return HarnessProbe {
                id: "omp".into(),
                available: false,
                version: String::new(),
                models: Vec::new(),
                binary: self.binary.clone(),
            };
        };
        let mut models = Vec::new();
        if let Ok(env_model) = std::env::var("OMP_MODEL") {
            let m = env_model.trim().to_string();
            if !m.is_empty() {
                models.push(m);
            }
        }
        HarnessProbe {
            id: "omp".into(),
            available: true,
            version,
            models,
            binary: self.binary.clone(),
        }
    }

    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError> {
        let binary = self.executable()?;
        probe_version(binary).await.map_err(|e| {
            AgentError::Unavailable(format!("omp executable not available at {binary}: {e}"))
        })?;
        self.cwd(&spec.cwd).await?;
        Ok(AgentHandle {
            member_id: spec.member_id,
            harness: "omp".into(),
            spec: spec.clone(),
            child: Default::default(),
            interrupted: Default::default(),
        })
    }

    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError> {
        let cwd = self.cwd(&handle.spec.cwd).await?;
        let model = handle.spec.model.as_str();
        let session_id = handle
            .spec
            .native_session_id
            .clone()
            .unwrap_or_else(|| Self::session_id(handle.spec.member_id));
        let mut full_prompt = String::new();
        if !handle.spec.role_prompt.trim().is_empty() {
            full_prompt.push_str("[ROLE]\n");
            full_prompt.push_str(handle.spec.role_prompt.trim());
            full_prompt.push_str("\n[/ROLE]\n\n");
        }
        full_prompt.push_str(text);
        let argv = self.argv(model, &cwd, Some(&session_id), &full_prompt);
        let mut turn = run_cli(handle, &argv, None, consume_line).await?;
        turn.native_session_id = Some(session_id);
        Ok(turn)
    }

    async fn interrupt(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        kill_child(handle).await
    }

    async fn close(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        kill_child(handle).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::worktree::TempRoot;

    #[test]
    fn argv_uses_configured_omp_path_and_windows_cwd() {
        let binary = "/mnt/c/Program Files/omp.EXE";
        let adapter = OmpAdapter {
            binary: configured_binary(Some(OsStr::new(binary)), OsStr::new("")),
        };
        assert!(is_windows_binary(Path::new(&adapter.binary)));
        let argv = adapter.argv(
            "opus",
            "//wsl.localhost/Ubuntu/tmp/room-1",
            Some("00000000-0000-4000-8000-000000000001"),
            "hello",
        );
        assert_eq!(argv[0], binary);
        assert_eq!(argv[6], "//wsl.localhost/Ubuntu/tmp/room-1");
        assert_eq!(argv[1], "-p");
        assert!(argv.contains(&"--mode=json".to_string()));
        assert!(argv.contains(&"--cwd".to_string()));
        assert!(argv.contains(&"--session-id=00000000-0000-4000-8000-000000000001".to_string()));
        assert_eq!(argv.last().unwrap(), "hello");
        let mention = adapter.argv("opus", "C:/repo", None, "@Alpha 汇报");
        assert_eq!(mention.last().unwrap(), "请处理：@Alpha 汇报");
        assert_eq!(
            OmpAdapter::session_id(1),
            "00000000-0000-4000-8000-000000000001"
        );
    }

    #[test]
    fn consumes_json_and_plain_output() {
        let mut turn = AgentTurn::default();
        let mut usage = Usage::default();
        consume_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"收到"}]},"usage":{"input":14887,"output":5}}"#,
            &mut turn,
            &mut usage,
        );
        consume_line("plain result", &mut turn, &mut usage);
        assert_eq!(usage.input_tokens, 14887);
        assert_eq!(usage.output_tokens, 5);
        assert_eq!(turn.text, "收到\nplain result");
        assert_eq!(usage.total(), 14892);
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m"), "ok");
    }

    #[test]
    fn converts_wsl_path_to_windows() {
        for (input, expected) in [
            (
                r"\\wsl.localhost\Ubuntu\tmp\room",
                "//wsl.localhost/Ubuntu/tmp/room",
            ),
            (r"\\wsl$\Debian\repo", "//wsl$/Debian/repo"),
            ("C:\\Work Trees\\room\r\n", "C:/Work Trees/room"),
        ] {
            assert_eq!(normalize_windows_path(input).unwrap(), expected);
        }
        for bad in [
            "",
            "relative",
            "C:relative",
            r"C:\",
            r"D:\repo\..\outside",
            r"D:\.\room",
            r"C:\repo/../outside",
            r"\\server\share",
            r"\\wsl$\Ubuntu",
            r"\\wsl$\\room",
            r"\\wsl.localhost\..\room",
            "C:\\room\nextra",
            "C:\\room\0",
            "a中repo",
        ] {
            assert!(normalize_windows_path(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_omp_uses_validated_linux_worktree() {
        use std::os::unix::fs::symlink;

        let temp = TempRoot::new();
        let path = temp.0.as_os_str();
        let exe = temp.0.join("omp.exe");
        let native = temp.0.join("omp");
        symlink(env::current_exe().unwrap(), &exe).unwrap();
        assert_eq!(configured_binary(None, path), exe.to_str().unwrap());
        symlink(env::current_exe().unwrap(), &native).unwrap();
        let adapter = OmpAdapter {
            binary: configured_binary(None, path),
        };
        assert_eq!(adapter.binary, native.to_str().unwrap());
        assert_eq!(
            configured_binary(Some(exe.as_os_str()), path),
            exe.to_str().unwrap()
        );
        assert!(adapter.cwd(Path::new(".")).await.is_err());
        assert!(adapter.cwd(&temp.0).await.is_err());
        std::fs::write(temp.0.join(".git"), "gitdir: example").unwrap();
        let cwd = adapter.cwd(&temp.0).await.unwrap();
        assert_eq!(cwd, temp.0.to_str().unwrap());
        assert_eq!(adapter.argv("opus", &cwd, None, "hello")[6], cwd);
        let link = temp.0.join("link");
        symlink(&temp.0, &link).unwrap();
        assert!(adapter.cwd(&link).await.is_err());
        assert!(adapter.cwd(&temp.0.join("../outside")).await.is_err());
    }

    #[tokio::test]
    async fn missing_executable_is_unavailable() {
        let temp = TempRoot::new();
        let missing = temp.0.join("missing");
        let adapter = OmpAdapter {
            binary: configured_binary(Some(missing.as_os_str()), OsStr::new("")),
        };
        let probe = adapter.probe().await;
        assert!(!probe.available);
        assert_eq!(probe.binary, missing.to_str().unwrap());
        let spec = AgentLaunchSpec {
            member_id: 1,
            model: String::new(),
            cwd: temp.0.clone(),
            role_prompt: String::new(),
            native_session_id: None,
            timeout: Duration::from_secs(1),
        };
        assert!(matches!(
            adapter.start(&spec).await,
            Err(AgentError::Unavailable(_))
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wslpath_converts_real_worktree_when_installed_on_wsl() {
        if env::var_os("WSL_DISTRO_NAME").is_none() || wslpath_binary().is_err() {
            return;
        }
        let temp = TempRoot::new();
        std::fs::create_dir(temp.0.join(".git")).unwrap();
        let win = windows_path(&temp.0).await.unwrap();
        assert!(!win.contains('\\'));
        assert!(win.ends_with(temp.0.file_name().unwrap().to_str().unwrap()));
    }
}
