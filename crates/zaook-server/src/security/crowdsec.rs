//! CrowdSec 只读状态与活跃决策面板。只通过固定 argv 调用 `cscli` / `crowdsec` /
//! `cs-firewall-bouncer` / `systemctl`，绝不经过 shell，也不修改 CrowdSec 配置或封禁列表。

use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use axum::Json;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use crate::{
    api::{ApiResponse, FileAccess},
    audit::sanitize_text,
    error::AppError,
};

const DECISION_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_DECISION_LIMIT: usize = 100;
const MAX_DECISION_LIMIT: usize = 200;
const MAX_TEXT_CHARS: usize = 200;
const BOUNCER_SERVICE: &str = "crowdsec-nginx-bouncer";
const BOUNCER_FALLBACK_SERVICE: &str = "crowdsec-firewall-bouncer";
const DECISIONS_UNAVAILABLE: &str = "crowdsec_decisions_unavailable";

const GUIDE: [&str; 6] = [
    "安装 Security Engine：按官方文档执行 curl -s https://install.crowdsec.net | sudo sh，再安装 crowdsec 包并启动服务。",
    "安装 Nginx bouncer：sudo apt install crowdsec-nginx-bouncer，在 /etc/crowdsec/bouncers/crowdsec-nginx-bouncer.conf 中配置 API 密钥并重载 Nginx；若使用 nftables 封禁，可安装 crowdsec-firewall-bouncer。",
    "启用 AppSec / Coraza OWASP CRS：安装 crowdsecurity/appsec-generic-rules 等规则集，并在 bouncer 中开启 AppSec 拦截以执行 OWASP CRS 检测。",
    "验证决策：执行 sudo cscli decisions list -o json 查看活跃封禁；可用 cscli decisions add / delete 手动添加或解除测试决策。",
    "分工配合：CrowdSec 负责日志行为检测、AppSec 与众包 IP 决策；面板内置 WAF / IP 封禁 / Fail2ban 负责本机规则与防误锁校验，注意避免重复封禁。",
    "本页只读展示 cscli / systemctl 状态与当前决策，不会修改 CrowdSec 引擎、bouncer 或封禁列表；排障请查看 docs/crowdsec-integration.md。",
];

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(super) struct CrowdSecEngine {
    pub installed: bool,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(super) struct CrowdSecBouncer {
    pub installed: bool,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(super) struct CrowdSecDecision {
    pub id: i64,
    pub value: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub scope: String,
    pub reason: String,
    pub until: String,
    pub country: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(super) struct CrowdSecStatus {
    pub cscli_available: bool,
    pub engine: CrowdSecEngine,
    pub bouncer: CrowdSecBouncer,
    pub decisions: Vec<CrowdSecDecision>,
    pub decisions_truncated: bool,
    /// 读取决策失败时的错误码（`crowdsec_decisions_unavailable`），正常时为 `None`。
    pub decisions_error: Option<&'static str>,
    pub guide: Vec<String>,
}

fn bin(key: &str, default: &str) -> PathBuf {
    env::var_os(key)
        .map(PathBuf::from)
        .unwrap_or_else(|| default.into())
}

fn decision_limit() -> usize {
    env::var("ZAOOK_CROWDSEC_DECISION_LIMIT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_DECISION_LIMIT)
        .clamp(1, MAX_DECISION_LIMIT)
}

/// 脱敏并截断为单行文本（≤200 字符，禁止控制字符）。
fn clean_text(raw: &str) -> String {
    sanitize_text(raw)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect()
}

fn field_text(value: &Value) -> String {
    match value {
        Value::String(s) => clean_text(s),
        Value::Null => String::new(),
        other => clean_text(&other.to_string()),
    }
}

fn field_id(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// 从 `crowdsec --version` 等输出中提取版本号，失败时返回清洗后的首行。
fn extract_version(output: &str) -> String {
    for token in output.split_whitespace() {
        let trimmed =
            token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        let digits = trimmed
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
        if digits.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && digits.bytes().filter(|b| *b == b'.').count() >= 1
            && digits.len() <= 40
        {
            return clean_text(digits);
        }
    }
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(clean_text)
        .unwrap_or_default()
}

/// 执行固定 argv 命令；`None` 表示二进制缺失、无法启动或超时。
async fn run_raw(bin: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = timeout(limit, cmd.output()).await.ok()?.ok()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stderr).into_owned();
    }
    Some(text)
}

/// 探测二进制是否存在以及其版本。
async fn probe_version(bin: &Path) -> (bool, String) {
    match run_raw(bin, &["--version"], DECISION_TIMEOUT).await {
        Some(text) => (true, extract_version(&text)),
        None => (false, String::new()),
    }
}

/// 规范化 `systemctl is-active -- <unit>` 输出。
fn normalize_service(output: Option<String>) -> &'static str {
    match output
        .as_deref()
        .and_then(|s| s.lines().next())
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("active") => "active",
        Some("inactive") => "inactive",
        _ => "unknown",
    }
}

async fn service_state(systemctl: &Path, unit: &str) -> &'static str {
    match run_raw(systemctl, &["is-active", "--", unit], DECISION_TIMEOUT).await {
        Some(output) => normalize_service(Some(output)),
        None => {
            // systemctl 缺失时 spawn 失败，返回 unavailable；启动后超时视为 unknown。
            if systemctl.exists() {
                "unknown"
            } else {
                "unavailable"
            }
        }
    }
}

async fn bouncer_service_state(systemctl: &Path) -> String {
    let primary = service_state(systemctl, BOUNCER_SERVICE).await;
    if matches!(primary, "active" | "unavailable") {
        return primary.into();
    }
    let fallback = service_state(systemctl, BOUNCER_FALLBACK_SERVICE).await;
    if fallback == "active" {
        fallback.into()
    } else {
        primary.into()
    }
}

fn parse_decisions(raw: &str, limit: usize) -> (Vec<CrowdSecDecision>, bool, Option<&'static str>) {
    let Ok(Value::Array(groups)) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), false, Some(DECISIONS_UNAVAILABLE));
    };
    let mut all = Vec::new();
    for group in &groups {
        let reason = group.get("reason").map(field_text).unwrap_or_default();
        let group_id = field_id(group.get("id"));
        let entries: Vec<&Value> = match group.get("decisions") {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(_) => continue,
            None if group.get("value").is_some() => vec![group],
            None => continue,
        };
        for entry in entries {
            let kind = entry
                .get("type")
                .or_else(|| entry.get("action"))
                .or_else(|| group.get("action"))
                .map(field_text)
                .unwrap_or_default();
            let until = entry
                .get("until")
                .or_else(|| entry.get("expiration"))
                .or_else(|| group.get("expiration"))
                .map(field_text)
                .unwrap_or_default();
            all.push(CrowdSecDecision {
                id: field_id(Some(entry.get("id").unwrap_or(&Value::Null))).max(group_id),
                value: entry.get("value").map(field_text).unwrap_or_default(),
                kind,
                scope: entry.get("scope").map(field_text).unwrap_or_default(),
                reason: entry
                    .get("reason")
                    .map(field_text)
                    .unwrap_or_else(|| reason.clone()),
                until,
                country: entry
                    .get("country")
                    .or_else(|| group.get("country"))
                    .map(field_text)
                    .unwrap_or_default(),
            });
        }
    }
    let truncated = all.len() > limit;
    all.truncate(limit);
    (all, truncated, None)
}

async fn collect() -> CrowdSecStatus {
    let cscli = bin("ZAOOK_CROWDSEC_CLI_BIN", "cscli");
    let crowdsec = bin("ZAOOK_CROWDSEC_BIN", "crowdsec");
    let bouncer_bin = bin("ZAOOK_CROWDSEC_BOUNCER_BIN", "cs-firewall-bouncer");
    let systemctl = bin("ZAOOK_SYSTEMCTL_BIN", "systemctl");
    let limit = decision_limit();

    let (cscli_available, _) = probe_version(&cscli).await;
    let (engine_installed, engine_version) = probe_version(&crowdsec).await;
    let (bouncer_installed, _) = probe_version(&bouncer_bin).await;
    let engine_service = service_state(&systemctl, "crowdsec").await;
    let bouncer_service = bouncer_service_state(&systemctl).await;

    let (decisions, decisions_truncated, decisions_error) = if cscli_available {
        match run_raw(
            &cscli,
            &["decisions", "list", "-o", "json"],
            DECISION_TIMEOUT,
        )
        .await
        {
            Some(raw) => parse_decisions(&raw, limit),
            None => (Vec::new(), false, Some(DECISIONS_UNAVAILABLE)),
        }
    } else {
        (Vec::new(), false, Some(DECISIONS_UNAVAILABLE))
    };

    CrowdSecStatus {
        cscli_available,
        engine: CrowdSecEngine {
            installed: engine_installed,
            service: engine_service.into(),
            version: engine_version,
        },
        bouncer: CrowdSecBouncer {
            installed: bouncer_installed,
            service: bouncer_service,
            name: BOUNCER_SERVICE.into(),
        },
        decisions,
        decisions_truncated,
        decisions_error,
        guide: GUIDE.iter().map(|s| clean_text(s)).collect(),
    }
}

pub(super) async fn status(
    access: FileAccess,
) -> Result<Json<ApiResponse<CrowdSecStatus>>, AppError> {
    let started = Instant::now();
    let data = collect().await;
    let result = Ok::<_, AppError>(Json(ApiResponse { data }));
    access
        .audited(
            "security.crowdsec.status",
            "crowdsec",
            json!({}),
            started,
            result,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        sync::{Mutex, MutexGuard},
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    const ALL_KEYS: [&str; 5] = [
        "ZAOOK_CROWDSEC_CLI_BIN",
        "ZAOOK_CROWDSEC_BIN",
        "ZAOOK_CROWDSEC_BOUNCER_BIN",
        "ZAOOK_SYSTEMCTL_BIN",
        "ZAOOK_CROWDSEC_DECISION_LIMIT",
    ];

    struct TestEnv {
        _guard: MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
        dir: PathBuf,
    }

    impl TestEnv {
        fn new(tag: &str) -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = ALL_KEYS
                .iter()
                .map(|key| (*key, env::var_os(key)))
                .collect();
            let dir = env::temp_dir().join(format!(
                "zaook-crowdsec-{}-{tag}-{}",
                std::process::id(),
                Instant::now().elapsed().as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            for key in ALL_KEYS {
                unsafe { env::remove_var(key) };
            }
            Self {
                _guard: guard,
                saved,
                dir,
            }
        }

        fn script(&self, name: &str, body: &str) -> PathBuf {
            let path = self.dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn set(&self, key: &str, value: &Path) {
            unsafe { env::set_var(key, value) };
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(v) => unsafe { env::set_var(key, v) },
                    None => unsafe { env::remove_var(key) },
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn probes_versions_and_service_states_with_fixed_argv() {
        let env = TestEnv::new("probe");
        let log = env.dir.join("argv.log");
        let log_str = log.to_string_lossy().into_owned();
        let log_arg = log_str.replace('\\', "\\\\");
        let cscli = env.script(
            "cscli",
            &format!(
                "printf '%s\\n' \"$*\" >> \"{log_arg}\"\ncase \"$1 $2 $3\" in '--version '*) echo 'cscli version: 1.7.8';; 'decisions list -o') echo '[]';; esac"
            ),
        );
        let crowdsec = env.script("crowdsec", "echo 'crowdsec version: 1.7.8'");
        let bouncer = env.script("cs-firewall-bouncer", "echo 'cs-firewall-bouncer 0.0.8'");
        let systemctl = env.script(
            "systemctl",
            &format!("printf '%s\\n' \"$*\" >> \"{log_arg}\"\necho active"),
        );
        env.set("ZAOOK_CROWDSEC_CLI_BIN", &cscli);
        env.set("ZAOOK_CROWDSEC_BIN", &crowdsec);
        env.set("ZAOOK_CROWDSEC_BOUNCER_BIN", &bouncer);
        env.set("ZAOOK_SYSTEMCTL_BIN", &systemctl);

        let status = collect().await;
        assert!(status.cscli_available);
        assert!(status.engine.installed);
        assert_eq!(status.engine.version, "1.7.8");
        assert_eq!(status.engine.service, "active");
        assert!(status.bouncer.installed);
        assert_eq!(status.bouncer.name, "crowdsec-nginx-bouncer");
        assert_eq!(status.bouncer.service, "active");
        assert_eq!(status.decisions_error, None);
        assert!((4..=6).contains(&status.guide.len()));

        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        for expected in [
            "--version",
            "decisions list -o json",
            "is-active -- crowdsec",
            "is-active -- crowdsec-nginx-bouncer",
        ] {
            assert!(
                lines.iter().any(|l| l == expected),
                "missing argv {expected}"
            );
        }
        for line in &lines {
            assert!(
                !line.contains([';', '|', '&', '`', '$', '>', '<']),
                "shell metacharacter in argv: {line}"
            );
        }
    }

    #[tokio::test]
    async fn flattens_decisions_and_truncates_with_limit() {
        let env = TestEnv::new("flatten");
        let payload = r#"[
          {"id":10,"reason":"crowdsecurity/http-probing","country":"US","decisions":[
            {"id":101,"value":"1.2.3.4","type":"ban","scope":"Ip","until":"2026-12-31T12:00:00Z","country":"US"},
            {"id":102,"value":"1.2.3.5","type":"ban","scope":"Ip","until":"2026-12-31T12:00:00Z","country":""}
          ]},
          {"id":11,"reason":"line1\nline2 token=secret123 ","decisions":[
            {"id":103,"value":"2001:db8::9","type":"captcha","scope":"Range","until":"2026-12-31T13:00:00Z","country":"DE"},
            {"id":104,"value":"5.6.7.8","type":"ban","scope":"Ip","until":"2026-12-31T14:00:00Z","country":""}
          ]}
        ]"#;
        let json_file = env.dir.join("decisions.json");
        fs::write(&json_file, payload).unwrap();
        let json_arg = json_file.to_string_lossy().replace('\\', "\\\\");
        let cscli = env.script(
            "cscli",
            &format!(
                "case \"$*\" in '--version') echo 'cscli 1.7.8';; *) cat \"{json_arg}\";; esac"
            ),
        );
        let missing = env.dir.join("missing-bin");
        env.set("ZAOOK_CROWDSEC_CLI_BIN", &cscli);
        env.set("ZAOOK_CROWDSEC_BIN", &missing);
        env.set("ZAOOK_CROWDSEC_BOUNCER_BIN", &missing);
        env.set("ZAOOK_SYSTEMCTL_BIN", &missing);
        unsafe { env::set_var("ZAOOK_CROWDSEC_DECISION_LIMIT", "2") };

        let status = collect().await;
        assert_eq!(status.decisions.len(), 2);
        assert!(status.decisions_truncated);
        assert_eq!(status.decisions_error, None);
        let first = &status.decisions[0];
        assert_eq!(first.id, 101);
        assert_eq!(first.value, "1.2.3.4");
        assert_eq!(first.kind, "ban");
        assert_eq!(first.scope, "Ip");
        assert_eq!(first.reason, "crowdsecurity/http-probing");
        assert_eq!(first.until, "2026-12-31T12:00:00Z");
        assert_eq!(first.country, "US");
        let third = parse_decisions(payload, 4).0;
        assert_eq!(third[2].id, 103);
        assert!(!third[2].reason.contains('\n'));
        assert!(!third[2].reason.contains("secret123"));
        assert!(third[2].reason.contains("***"));
        assert!(third[2].reason.chars().count() <= MAX_TEXT_CHARS);

        let long_reason = "a".repeat(500);
        let long_json = json!([{"reason": long_reason, "decisions": [
            {"id": 1, "value": "1.2.3.4", "type": "ban", "scope": "Ip", "until": "", "country": ""}
        ]}]);
        let (rows, _, err) = parse_decisions(&long_json.to_string(), 100);
        assert_eq!(err, None);
        assert_eq!(rows[0].reason.chars().count(), MAX_TEXT_CHARS);
    }

    #[tokio::test]
    async fn tolerates_invalid_json_missing_binaries_and_timeout() {
        let env = TestEnv::new("errors");
        let missing = env.dir.join("missing-bin");
        let cscli = env.script(
            "cscli",
            "case \"$*\" in '--version') echo 'cscli 1.7.8';; *) echo '{not json';; esac",
        );
        env.set("ZAOOK_CROWDSEC_CLI_BIN", &cscli);
        env.set("ZAOOK_CROWDSEC_BIN", &missing);
        env.set("ZAOOK_CROWDSEC_BOUNCER_BIN", &missing);
        env.set("ZAOOK_SYSTEMCTL_BIN", &missing);

        let status = collect().await;
        assert!(status.cscli_available);
        assert!(!status.engine.installed);
        assert_eq!(status.engine.service, "unavailable");
        assert_eq!(status.bouncer.service, "unavailable");
        assert!(status.decisions.is_empty());
        assert_eq!(status.decisions_error, Some(DECISIONS_UNAVAILABLE));

        env.set("ZAOOK_CROWDSEC_CLI_BIN", &missing);
        let status = collect().await;
        assert!(!status.cscli_available);
        assert!(status.decisions.is_empty());
        assert_eq!(status.decisions_error, Some(DECISIONS_UNAVAILABLE));

        let slow = env.script(
            "cscli-slow",
            "case \"$*\" in '--version') echo 'cscli 1.7.8';; *) exec sleep 10;; esac",
        );
        env.set("ZAOOK_CROWDSEC_CLI_BIN", &slow);
        let status = collect().await;
        assert!(status.cscli_available);
        assert!(status.decisions.is_empty());
        assert_eq!(status.decisions_error, Some(DECISIONS_UNAVAILABLE));
    }

    #[test]
    fn clamps_decision_limit_and_normalizes_service() {
        let _env = TestEnv::new("limits");
        assert_eq!(decision_limit(), DEFAULT_DECISION_LIMIT);
        for (raw, expected) in [
            ("0", 1),
            ("1", 1),
            ("150", 150),
            ("9999", MAX_DECISION_LIMIT),
            ("abc", DEFAULT_DECISION_LIMIT),
        ] {
            unsafe { env::set_var("ZAOOK_CROWDSEC_DECISION_LIMIT", raw) };
            assert_eq!(decision_limit(), expected, "{raw}");
        }
        assert_eq!(normalize_service(Some("active\n".into())), "active");
        assert_eq!(normalize_service(Some("inactive\n".into())), "inactive");
        assert_eq!(normalize_service(Some("failed\n".into())), "unknown");
        assert_eq!(normalize_service(None), "unknown");
        assert_eq!(extract_version("crowdsec version: 1.7.8"), "1.7.8");
    }
}
