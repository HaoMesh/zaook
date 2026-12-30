//! OMP CLI 适配器：通过 `/mnt/c/Users/AAWU/AppData/Local/Tern/omp/bin/omp.exe` 执行
//! `-p --model <M> --cwd <WindowsPath>`，使用 `wslpath -w` 转换 worktree 路径；
//! 解析 `--mode=json` NDJSON 与纯文本输出，支持会话 ID、超时与 kill 中断。

use std::{path::Path, time::Duration};

use serde_json::Value;

use crate::agents::{
    AgentError,
    adapter::{
        AdapterCapabilities, AgentAdapter, AgentEvent, AgentHandle, AgentLaunchSpec, AgentTurn,
        HarnessProbe, Usage, extract_text, kill_child, parse_json_line, run_cli,
    },
    worktree::{canonical_no_symlink, run_argv},
};

pub const OMP_BIN: &str = "/mnt/c/Users/AAWU/AppData/Local/Tern/omp/bin/omp.exe";
pub const DEFAULT_MODEL: &str = "codex-aeon/gpt-6.2-sol";

#[derive(Debug, Clone, Default)]
pub struct OmpAdapter;

impl OmpAdapter {
    pub fn new() -> Self {
        Self
    }

    /// 构造固定 argv；prompt 作为最后一个位置参数，不经 shell。
    pub fn build_argv(
        model: &str,
        cwd_win: &str,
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
        let mut argv = vec![
            OMP_BIN.to_string(),
            "-p".into(),
            "--mode=json".into(),
            "--model".into(),
            model.to_string(),
            "--cwd".into(),
            cwd_win.to_string(),
        ];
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

/// 用 `wslpath -w` 将 WSL Linux 路径转换为 Windows 路径，并校验结果。
pub async fn windows_path(linux_path: &Path) -> Result<String, AgentError> {
    let canonical = canonical_no_symlink(linux_path)
        .map_err(|e| AgentError::Validation(format!("invalid cwd: {e}")))?;
    let text = canonical.to_string_lossy().to_string();
    let out = run_argv(
        Path::new("/"),
        &["wslpath", "-w", &text],
        None,
        Duration::from_secs(10),
    )
    .await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("wslpath -w: {}", out.combined())));
    }
    let win = out.stdout.trim().to_string();
    if !(win.len() > 3 && win.as_bytes()[0].is_ascii_alphabetic() && &win[1..3] == ":\\"
        || win.starts_with("\\\\wsl.localhost\\")
        || win.starts_with("\\\\wsl$\\"))
    {
        return Err(AgentError::Io(format!(
            "unexpected Windows path from wslpath: `{win}`"
        )));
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

async fn probe_version() -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(OMP_BIN);
    cmd.arg("--version").stdin(std::process::Stdio::null());
    crate::agents::sandbox::apply(&mut cmd, 15);
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "omp version probe timed out".to_string())?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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
        let version = match probe_version().await {
            Ok(v) => v,
            Err(_) => {
                return HarnessProbe {
                    id: "omp".into(),
                    available: false,
                    version: String::new(),
                    models: Vec::new(),
                    binary: OMP_BIN.into(),
                };
            }
        };
        let mut models = Vec::new();
        if let Ok(env_model) = std::env::var("OMP_MODEL") {
            let m = env_model.trim().to_string();
            if !m.is_empty() {
                models.push(m);
            }
        }
        if models.is_empty() {
            models.push(DEFAULT_MODEL.into());
        }
        HarnessProbe {
            id: "omp".into(),
            available: true,
            version,
            models,
            binary: OMP_BIN.into(),
        }
    }

    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError> {
        let probe = self.probe().await;
        if !probe.available {
            return Err(AgentError::Unavailable(format!(
                "omp executable not available at {OMP_BIN}"
            )));
        }
        // 启动即验证 wslpath 转换，避免首次 prompt 时才暴露路径错误。
        windows_path(&spec.cwd).await?;
        Ok(AgentHandle {
            member_id: spec.member_id,
            harness: "omp".into(),
            spec: spec.clone(),
            child: Default::default(),
            interrupted: Default::default(),
        })
    }

    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError> {
        let cwd_win = windows_path(&handle.spec.cwd).await?;
        let model = if handle.spec.model.trim().is_empty() {
            DEFAULT_MODEL
        } else {
            handle.spec.model.as_str()
        };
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
        let argv = Self::build_argv(model, &cwd_win, Some(&session_id), &full_prompt);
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

    #[test]
    fn argv_uses_fixed_omp_path_and_windows_cwd() {
        let argv = OmpAdapter::build_argv(
            "opus",
            "\\\\wsl.localhost\\Ubuntu\\root\\zaook-worktrees\\room-1",
            Some("00000000-0000-4000-8000-000000000001"),
            "hello",
        );
        assert_eq!(argv[0], OMP_BIN);
        assert_eq!(argv[1], "-p");
        assert!(argv.contains(&"--mode=json".to_string()));
        assert!(argv.contains(&"--cwd".to_string()));
        assert!(argv.contains(&"--session-id=00000000-0000-4000-8000-000000000001".to_string()));
        assert_eq!(argv.last().unwrap(), "hello");
        let mention = OmpAdapter::build_argv("opus", "C:/repo", None, "@Alpha 汇报");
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

    #[tokio::test]
    async fn converts_wsl_path_to_windows() {
        let win = windows_path(Path::new("/root/zaook")).await.unwrap();
        assert!(win.starts_with("//wsl.localhost/") || win.contains(":/"));
        assert!(
            !win.contains('\\'),
            "WSL->Win32 argv needs forward slashes: {win}"
        );
    }
}
