//! AgentAdapter trait、能力声明与 NDJSON 流式事件归一化。
//! 具体供应商在 `harness_agy.rs` / `harness_omp.rs` 中实现真实子进程调用。

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::Mutex,
    time::sleep,
};

use crate::agents::{AgentError, harness_agy::AgyAdapter, harness_omp::OmpAdapter};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdapterCapabilities {
    pub stream: bool,
    pub interrupt: bool,
    pub session_resume: bool,
    pub handoff: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessProbe {
    pub id: String,
    pub available: bool,
    pub version: String,
    pub models: Vec<String>,
    pub binary: String,
}

#[derive(Debug, Clone)]
pub struct AgentLaunchSpec {
    pub member_id: i64,
    pub model: String,
    pub cwd: PathBuf,
    pub role_prompt: String,
    pub native_session_id: Option<String>,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct AgentHandle {
    pub member_id: i64,
    pub harness: String,
    pub spec: AgentLaunchSpec,
    pub child: Arc<Mutex<Option<tokio::process::Child>>>,
    pub interrupted: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEvent {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
}

impl Usage {
    pub fn total(&self) -> i64 {
        (self.input_tokens + self.output_tokens).max(0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentTurn {
    pub text: String,
    pub events: Vec<AgentEvent>,
    pub usage: Usage,
    pub native_session_id: Option<String>,
    pub interrupted: bool,
}

#[allow(async_fn_in_trait)]
pub trait AgentAdapter: Send + Sync {
    fn harness_id(&self) -> &'static str;
    fn capabilities(&self) -> AdapterCapabilities;
    async fn probe(&self) -> HarnessProbe;
    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError>;
    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError>;
    async fn interrupt(&self, handle: &AgentHandle) -> Result<(), AgentError>;
    async fn close(&self, handle: &AgentHandle) -> Result<(), AgentError>;
}

/// 静态供应商注册表：避免 trait object 与 async 动态分发冲突。
pub enum Harness {
    Agy(AgyAdapter),
    Omp(OmpAdapter),
}

impl Harness {
    pub fn by_id(id: &str) -> Option<Self> {
        match id {
            "agy" => Some(Self::Agy(AgyAdapter::new())),
            "omp" => Some(Self::Omp(OmpAdapter::new())),
            _ => None,
        }
    }
}

impl AgentAdapter for Harness {
    fn harness_id(&self) -> &'static str {
        match self {
            Self::Agy(a) => a.harness_id(),
            Self::Omp(a) => a.harness_id(),
        }
    }

    fn capabilities(&self) -> AdapterCapabilities {
        match self {
            Self::Agy(a) => a.capabilities(),
            Self::Omp(a) => a.capabilities(),
        }
    }

    async fn probe(&self) -> HarnessProbe {
        match self {
            Self::Agy(a) => a.probe().await,
            Self::Omp(a) => a.probe().await,
        }
    }

    async fn start(&self, spec: &AgentLaunchSpec) -> Result<AgentHandle, AgentError> {
        match self {
            Self::Agy(a) => a.start(spec).await,
            Self::Omp(a) => a.start(spec).await,
        }
    }

    async fn prompt(&self, handle: &AgentHandle, text: &str) -> Result<AgentTurn, AgentError> {
        match self {
            Self::Agy(a) => a.prompt(handle, text).await,
            Self::Omp(a) => a.prompt(handle, text).await,
        }
    }

    async fn interrupt(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        match self {
            Self::Agy(a) => a.interrupt(handle).await,
            Self::Omp(a) => a.interrupt(handle).await,
        }
    }

    async fn close(&self, handle: &AgentHandle) -> Result<(), AgentError> {
        match self {
            Self::Agy(a) => a.close(handle).await,
            Self::Omp(a) => a.close(handle).await,
        }
    }
}

pub async fn probe_all() -> Vec<HarnessProbe> {
    let mut out = Vec::new();
    for id in ["agy", "omp"] {
        if let Some(h) = Harness::by_id(id) {
            out.push(h.probe().await);
        }
    }
    out
}

/// 解析 NDJSON 行；无效行静默跳过（CLI 常把日志混进 stdout）。
pub fn parse_json_line(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

/// 从 stream-json 值中抽取可读文本，兼容常见字段布局。
pub fn extract_text(v: &Value) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(s) = v.get("text").and_then(Value::as_str) {
        parts.push(s.to_string());
    }
    if let Some(s) = v.get("delta").and_then(Value::as_str) {
        parts.push(s.to_string());
    }
    if let Some(content) = v.get("message").and_then(|m| m.get("content")) {
        collect_content(content, &mut parts);
    } else if let Some(content) = v.get("content") {
        collect_content(content, &mut parts);
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn collect_content(content: &Value, parts: &mut Vec<String>) {
    match content {
        Value::String(s) => parts.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                if item.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = item.get("text").and_then(Value::as_str)
                {
                    parts.push(t.to_string());
                }
            }
        }
        _ => {}
    }
}

pub fn extract_usage(v: &Value) -> Option<Usage> {
    let obj = v.get("usage").or_else(|| v.get("token_usage"))?;
    let get = |key: &str| obj.get(key).and_then(Value::as_i64).unwrap_or(0);
    let input = get("input_tokens").max(get("prompt_tokens"));
    let output = get("output_tokens").max(get("completion_tokens"));
    if input + output > 0 {
        Some(Usage {
            input_tokens: input,
            output_tokens: output,
        })
    } else {
        None
    }
}

/// 运行真实子进程并按行解析 stdout；支持超时与 `@!` 中断 kill。
pub(crate) async fn run_cli(
    handle: &AgentHandle,
    argv: &[String],
    stdin_prompt: Option<&str>,
    on_line: impl Fn(&str, &mut AgentTurn, &mut Usage) + Send + 'static,
) -> Result<AgentTurn, AgentError> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| AgentError::Validation("empty adapter argv".into()))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&handle.spec.cwd)
        .stdin(if stdin_prompt.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::agents::sandbox::apply(&mut cmd, handle.spec.timeout.as_secs());
    let mut child = cmd
        .spawn()
        .map_err(|e| AgentError::Unavailable(format!("cannot start `{program}`: {e}")))?;
    handle.interrupted.store(false, Ordering::SeqCst);
    if let Some(prompt) = stdin_prompt
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(prompt.as_bytes())
            .await
            .map_err(|e| AgentError::Io(format!("write agent stdin: {e}")))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| AgentError::Io(format!("close agent stdin: {e}")))?;
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    *handle.child.lock().await = Some(child);

    let out_handle = tokio::spawn(async move {
        let mut turn = AgentTurn::default();
        let mut usage = Usage::default();
        if let Some(out) = stdout {
            let mut reader = BufReader::new(out);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => on_line(&line, &mut turn, &mut usage),
                }
            }
        }
        (turn, usage)
    });
    let err_handle = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr {
            let mut chunk = [0u8; 4096];
            loop {
                match err.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < 8192 {
                            let take = n.min(8192 - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    enum Outcome {
        Exited(i32),
        Interrupted,
        TimedOut,
    }
    let child_ref = handle.child.clone();
    let interrupted_ref = handle.interrupted.clone();
    let timeout_dur = handle.spec.timeout;
    let outcome = tokio::select! {
        code = async {
            loop {
                {
                    let mut slot = child_ref.lock().await;
                    if let Some(c) = slot.as_mut() {
                        match c.try_wait() {
                            Ok(Some(status)) => break status.code().unwrap_or(-1),
                            Ok(None) => {}
                            Err(_) => break -1,
                        }
                    } else {
                        break -1;
                    }
                }
                sleep(Duration::from_millis(50)).await;
            }
        } => Outcome::Exited(code),
        _ = async {
            loop {
                if interrupted_ref.load(Ordering::SeqCst) {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        } => Outcome::Interrupted,
        _ = sleep(timeout_dur) => Outcome::TimedOut,
    };

    let (mut turn, usage) = out_handle.await.unwrap_or_default();
    let err_text = err_handle.await.unwrap_or_default();
    turn.usage = usage;
    match outcome {
        Outcome::Interrupted => {
            let _ = kill_child(handle).await;
            turn.interrupted = true;
            Ok(turn)
        }
        Outcome::TimedOut => {
            let _ = kill_child(handle).await;
            Err(AgentError::Timeout(format!(
                "`{program}` exceeded {}s timeout",
                timeout_dur.as_secs()
            )))
        }
        Outcome::Exited(code) => {
            *handle.child.lock().await = None;
            if code != 0 {
                let detail = if err_text.trim().is_empty() {
                    format!("exit code {code}")
                } else {
                    format!("exit code {code}: {}", err_text.trim())
                };
                return Err(AgentError::Io(format!(
                    "`{program}` failed: {}",
                    truncate(&detail, 1500)
                )));
            }
            Ok(turn)
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub(crate) async fn kill_child(handle: &AgentHandle) -> Result<(), AgentError> {
    handle.interrupted.store(true, Ordering::SeqCst);
    let mut slot = handle.child.lock().await;
    if let Some(child) = slot.as_mut() {
        crate::agents::sandbox::kill_group(child.id());
        let _ = child.kill().await;
        *slot = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_stream_json_events_and_usage() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello "},{"type":"text","text":"world"}]},"usage":{"input_tokens":12,"output_tokens":8}}"#;
        let v = parse_json_line(line).unwrap();
        assert_eq!(extract_text(&v).as_deref(), Some("hello world"));
        let u = extract_usage(&v).unwrap();
        assert_eq!(u.total(), 20);
        assert_eq!(
            extract_text(&json!({"type":"result","result":"done"})),
            None
        );
        assert!(parse_json_line("not json").is_none());
    }

    #[test]
    fn registry_knows_both_harnesses() {
        assert_eq!(Harness::by_id("agy").unwrap().harness_id(), "agy");
        assert_eq!(Harness::by_id("omp").unwrap().harness_id(), "omp");
        assert!(Harness::by_id("unknown").is_none());
    }
}
