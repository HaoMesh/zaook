//! Antigravity CLI (`agy`) 适配器：固定 argv `agy -p --model <M> --output-format stream-json`，
//! 真实子进程 + stdout NDJSON 解析 + kill/超时 + 版本与模型列表探测。

use std::time::Duration;

use serde_json::Value;

use crate::agents::{
    AGENT_TIMEOUT_SECS, AgentError,
    adapter::{
        AdapterCapabilities, AgentAdapter, AgentEvent, AgentHandle, AgentLaunchSpec, AgentTurn,
        HarnessProbe, Usage, configured_program, extract_text, extract_usage, kill_child,
        parse_json_line, probe_command, run_cli,
    },
};

fn binary() -> String {
    configured_program("ZAOOK_AGY_BIN", "agy")
}

#[derive(Debug, Clone, Default)]
pub struct AgyAdapter;

impl AgyAdapter {
    pub fn new() -> Self {
        Self
    }

    /// 固定参数集，禁止 shell 拼接；`--dangerously-skip-permissions` 仅用于已注册仓库 cwd。
    pub fn build_argv(model: &str) -> Vec<String> {
        let mut argv = vec![binary(), "-p".into()];
        if !model.trim().is_empty() {
            argv.extend(["--model".into(), model.trim().to_owned()]);
        }
        argv.extend([
            "--output-format".into(),
            "stream-json".into(),
            "--dangerously-skip-permissions".into(),
        ]);
        argv
    }
}

/// 解析单行 stream-json 事件，追加文本与 token 用量。
pub fn consume_line(line: &str, turn: &mut AgentTurn, usage: &mut Usage) {
    let Some(v) = parse_json_line(line) else {
        return;
    };
    if let Some(u) = extract_usage(&v) {
        usage.input_tokens = usage.input_tokens.max(u.input_tokens);
        usage.output_tokens = usage.output_tokens.max(u.output_tokens);
    }
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("event");
    if let Some(text) = extract_text(&v) {
        if !turn.text.is_empty() {
            turn.text.push('\n');
        }
        turn.text.push_str(&text);
        turn.events.push(AgentEvent {
            kind: kind.to_string(),
            text,
        });
    } else if kind == "result"
        && let Some(result) = v.get("result").and_then(Value::as_str)
        && turn.text.is_empty()
    {
        turn.text = result.to_string();
    } else if kind == "error" {
        let msg = v
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .unwrap_or("agent reported error");
        turn.events.push(AgentEvent {
            kind: "error".into(),
            text: msg.to_string(),
        });
        if turn.text.is_empty() {
            turn.text = format!("[agy error] {msg}");
        }
    }
}

impl AgentAdapter for AgyAdapter {
    fn harness_id(&self) -> &'static str {
        "agy"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            stream: true,
            interrupt: true,
            session_resume: false,
            handoff: true,
        }
    }

    async fn probe(&self) -> HarnessProbe {
        let binary = binary();
        let version = match probe_command(&[&binary, "--version"]).await {
            Ok(text) => text.lines().next().unwrap_or("").trim().to_string(),
            Err(_) => {
                return HarnessProbe {
                    id: "agy".into(),
                    available: false,
                    version: String::new(),
                    models: Vec::new(),
                    binary,
                };
            }
        };
        let mut models = Vec::new();
        for cmd in [
            &[binary.as_str(), "models", "list"][..],
            &[binary.as_str(), "--list-models"][..],
        ] {
            if let Ok(text) = probe_command(cmd).await {
                for line in text.lines() {
                    let trimmed = line.trim().trim_start_matches(['-', '*', ' ']);
                    if trimmed.len() > 2
                        && trimmed.len() < 96
                        && trimmed.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/')
                        })
                        && !models.contains(&trimmed.to_string())
                    {
                        models.push(trimmed.to_string());
                    }
                }
                if !models.is_empty() {
                    break;
                }
            }
        }
        HarnessProbe {
            id: "agy".into(),
            available: true,
            version,
            models,
            binary,
        }
    }

    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError> {
        let probe = self.probe().await;
        if !probe.available {
            return Err(AgentError::Unavailable("agy CLI not found in PATH".into()));
        }
        Ok(AgentHandle {
            member_id: spec.member_id,
            harness: "agy".into(),
            spec: spec.clone(),
            child: Default::default(),
            interrupted: Default::default(),
        })
    }

    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError> {
        let argv = Self::build_argv(&handle.spec.model);
        let mut full_prompt = String::new();
        if !handle.spec.role_prompt.trim().is_empty() {
            full_prompt.push_str("[ROLE]\n");
            full_prompt.push_str(handle.spec.role_prompt.trim());
            full_prompt.push_str("\n[/ROLE]\n\n");
        }
        full_prompt.push_str(text);
        run_cli(handle, &argv, Some(&full_prompt), consume_line).await
    }

    async fn interrupt(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        kill_child(handle).await
    }

    async fn close(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        kill_child(handle).await
    }
}

/// 便于 orchestrator 构造统一超时。
pub fn default_timeout() -> Duration {
    Duration::from_secs(AGENT_TIMEOUT_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn argv_is_fixed_and_shell_free() {
        let argv = AgyAdapter::build_argv("gemini-pro-orchestrator-neon");
        assert_eq!(
            &argv[1..],
            &[
                "-p",
                "--model",
                "gemini-pro-orchestrator-neon",
                "--output-format",
                "stream-json",
                "--dangerously-skip-permissions"
            ]
        );
    }

    #[test]
    fn consumes_stream_json_and_usage() {
        let mut turn = AgentTurn::default();
        let mut usage = Usage::default();
        consume_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"part1"}]},"usage":{"input_tokens":10,"output_tokens":5}}"#,
            &mut turn,
            &mut usage,
        );
        consume_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"part2"}]},"usage":{"input_tokens":20,"output_tokens":15}}"#,
            &mut turn,
            &mut usage,
        );
        assert_eq!(turn.text, "part1\npart2");
        assert_eq!(usage.total(), 35);
        assert_eq!(turn.events.len(), 2);

        let mut other = AgentTurn::default();
        let mut u = Usage::default();
        consume_line(
            &json!({"type":"result","result":"final"}).to_string(),
            &mut other,
            &mut u,
        );
        assert_eq!(other.text, "final");
    }
}
