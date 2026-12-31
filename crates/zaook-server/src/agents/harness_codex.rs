//! Native Codex CLI: JSONL on stdout, instructions on stdin, one thread per member.
use std::path::Path;

use super::{
    AgentError,
    adapter::{
        AdapterCapabilities, AgentAdapter, AgentEvent, AgentHandle, AgentLaunchSpec, AgentTurn,
        HarnessProbe, Usage, configured_program, extract_usage, kill_child, parse_json_line,
        probe_command, run_cli,
    },
    worktree::canonical_no_symlink,
};

pub struct CodexAdapter {
    binary: String,
}

impl CodexAdapter {
    pub(super) fn new() -> Self {
        Self {
            binary: configured_program("ZAOOK_CODEX_BIN", "codex"),
        }
    }

    fn argv(&self, model: &str, thread: Option<&str>) -> Result<Vec<String>, AgentError> {
        let mut args = vec![
            self.binary.clone(),
            "exec".into(),
            "--json".into(),
            "--sandbox".into(),
            "workspace-write".into(),
        ];
        if !model.trim().is_empty() {
            args.push(format!("--model={}", model.trim()));
        }
        if let Some(id) = thread {
            if !valid_thread_id(id) {
                return Err(AgentError::Validation("invalid Codex thread id".into()));
            }
            args.extend(["resume".into(), id.to_owned()]);
        }
        args.push("-".into());
        Ok(args)
    }
}

fn valid_thread_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn consume_line(line: &str, turn: &mut AgentTurn, usage: &mut Usage) {
    let Some(value) = parse_json_line(line) else {
        return;
    };
    match value["type"].as_str() {
        Some("thread.started") => {
            turn.native_session_id = value["thread_id"]
                .as_str()
                .filter(|id| valid_thread_id(id))
                .map(str::to_owned);
        }
        Some("item.completed") if value["item"]["type"] == "agent_message" => {
            let Some(text) = value["item"]["text"].as_str() else {
                return;
            };
            // Only the final user-facing response can delegate a follow-up. Tool output and
            // progress messages must never be parsed as @mentions or shared memory.
            if value["item"]["phase"] != "commentary" {
                turn.text = text.to_owned();
            }
            turn.events.push(AgentEvent {
                kind: "agent_message".into(),
                text: text.to_owned(),
            });
        }
        Some("turn.completed") => {
            *usage = extract_usage(&value).unwrap_or_default();
            turn.events.push(AgentEvent {
                kind: "completed".into(),
                text: String::new(),
            });
        }
        Some("turn.failed") => {
            turn.events.push(AgentEvent {
                kind: "failed".into(),
                text: String::new(),
            });
        }
        _ => {}
    }
}

impl AgentAdapter for CodexAdapter {
    fn harness_id(&self) -> &'static str {
        "codex"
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
        let version = probe_command(&[&self.binary, "--version"]).await.ok();
        let models = std::env::var("ZAOOK_CODEX_MODEL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect();
        HarnessProbe {
            id: self.harness_id().into(),
            available: version.is_some(),
            version: version.unwrap_or_default().trim().to_owned(),
            models,
            binary: self.binary.clone(),
        }
    }

    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError> {
        if !Path::new(&self.binary).is_absolute() || !self.probe().await.available {
            return Err(AgentError::Unavailable(
                "codex CLI unavailable; check PATH or ZAOOK_CODEX_BIN".into(),
            ));
        }
        canonical_no_symlink(&spec.cwd).map_err(|e| AgentError::Validation(e.to_string()))?;
        Ok(AgentHandle {
            member_id: spec.member_id,
            harness: self.harness_id().into(),
            spec: spec.clone(),
            child: Default::default(),
            interrupted: Default::default(),
        })
    }

    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError> {
        let spec = &handle.spec;
        let argv = self.argv(&spec.model, spec.native_session_id.as_deref())?;
        let role = spec.role_prompt.trim();
        let prompt;
        let input = if role.is_empty() {
            text
        } else {
            prompt = format!("[ROLE]\n{role}\n[/ROLE]\n\n{text}");
            &prompt
        };
        let turn = run_cli(handle, &argv, Some(input), consume_line).await?;
        if !turn.interrupted && turn.events.last().is_none_or(|e| e.kind != "completed") {
            return Err(AgentError::Io(
                "Codex turn failed or ended without a completion event".into(),
            ));
        }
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
    const THREAD: &str = "019fdeee-fbd9-700d-86e6-c96337777a0f";

    #[test]
    fn resume_is_explicit_and_never_selects_another_members_latest_thread() {
        let cli = CodexAdapter {
            binary: "/opt/bin/codex".into(),
        };
        let args = cli.argv("", None).unwrap();
        assert_eq!(
            args,
            [
                "/opt/bin/codex",
                "exec",
                "--json",
                "--sandbox",
                "workspace-write",
                "-"
            ]
        );
        assert_eq!(
            &cli.argv("my-model", Some(THREAD)).unwrap()[5..],
            ["--model=my-model", "resume", THREAD, "-"]
        );
        for invalid in ["--last", "another user", "", "missing"] {
            assert!(cli.argv("", Some(invalid)).is_err());
        }
    }

    #[test]
    fn consumes_completed_reply_and_usage_not_commands_or_progress() {
        let mut turn = AgentTurn::default();
        let mut usage = Usage::default();
        consume_line(
            &format!(r#"{{"type":"thread.started","thread_id":"{THREAD}"}}"#),
            &mut turn,
            &mut usage,
        );
        for line in [
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"@test checking"}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"@other"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":12,"cached_input_tokens":4,"output_tokens":3}}"#,
        ] {
            consume_line(line, &mut turn, &mut usage);
        }
        assert_eq!(turn.native_session_id.as_deref(), Some(THREAD));
        assert_eq!(turn.text, "done");
        assert_eq!(usage.total(), 15);
    }
}
