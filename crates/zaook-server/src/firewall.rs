//! 独立的防火墙模块。系统是唯一数据源，与网络页共用规则解析器和写锁。
//! UFW 的 id 是当前规则编号（每次删除后可能变化）。firewalld 的 id 是
//! port:80/tcp、service:http 或 rich:<完整规则>，作为单个 URL 路径段编码，
//! 删除时与当前默认区域逐字比对，不能将请求中的任意文本直接作为命令参数。

mod nft;

use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    audit::sanitize_text,
    error::AppError,
    network::{
        FIREWALL_WRITE_LOCK, FirewallRule, parse_firewalld, parse_ufw, valid_ports, valid_source,
    },
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/firewalls", get(list))
        .route("/firewalls/rules", post(add))
        .route("/firewalls/rules/{id}", delete(remove))
        .route("/firewalls/toggle", post(toggle))
        .route("/firewalls/reload", post(reload))
}

type Reply = Result<Json<ApiResponse<Status>>, AppError>;

#[derive(Debug, Serialize)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) action: String,
    pub(crate) protocol: String,
    pub(crate) port: String,
    pub(crate) source: String,
    pub(crate) comment: String,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    Ufw,
    Firewalld,
    Nftables,
    #[default]
    None,
}

impl Backend {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Backend::Ufw => "ufw",
            Backend::Firewalld => "firewalld",
            Backend::Nftables => "nftables",
            Backend::None => "none",
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Status {
    pub(crate) backend: Backend,
    pub(crate) available: bool,
    pub(crate) active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_incoming: Option<String>,
    pub(crate) rules: Vec<Rule>,
}

pub(crate) async fn status_snapshot() -> Status {
    Bins::from_env().status().await
}

fn ufw_status(output: &str) -> Option<Status> {
    let (active, rules) = parse_ufw("", output)?;
    let default_incoming = output.lines().find_map(|line| {
        let policy = line.trim().strip_prefix("Default:")?.trim();
        policy
            .split_once(" (incoming)")
            .map(|(value, _)| value.to_owned())
    });
    let rules = rules
        .into_iter()
        .map(|rule| {
            let (body, comment) = rule.raw.split_once('#').unwrap_or((&rule.raw, ""));
            let mut source = rule.source.unwrap_or_default();
            if source == "Anywhere" && body.trim_end().ends_with("(v6)") {
                source.push_str(" (v6)");
            }
            Rule {
                id: rule.id,
                action: rule.action.to_ascii_lowercase(),
                protocol: rule.protocol.unwrap_or_default(),
                port: rule
                    .port
                    .filter(|p| valid_ports(p, ':'))
                    .unwrap_or_default(),
                source,
                comment: comment.trim().into(),
            }
        })
        .collect();
    Some(Status {
        backend: Backend::Ufw,
        available: true,
        active,
        default_incoming,
        rules,
    })
}

fn firewalld_rule(rule: FirewallRule) -> Option<Rule> {
    // sources 是区域绑定而不是放行规则；不能把解除区域绑定当作删除规则。
    if rule.id.starts_with("source:") {
        return None;
    }
    Some(Rule {
        port: rule
            .port
            .unwrap_or_else(|| rule.id.strip_prefix("service:").unwrap_or_default().into()),
        id: rule.id,
        action: rule.action,
        protocol: rule.protocol.unwrap_or_default(),
        source: rule.source.unwrap_or_default(),
        comment: String::new(),
    })
}

fn firewalld_status(output: &str) -> Option<Status> {
    if !output.lines().any(|line| {
        matches!(
            line.trim().split_once(':'),
            Some(("ports" | "services" | "rich rules", _))
        )
    }) {
        return None;
    }
    Some(Status {
        backend: Backend::Firewalld,
        available: true,
        active: true,
        rules: parse_firewalld(output)
            .into_iter()
            .filter_map(firewalld_rule)
            .collect(),
        ..Status::default()
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleInput {
    pub(crate) action: String,
    protocol: String,
    pub(crate) port: String,
    #[serde(default)]
    pub(crate) source: String,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    enabled: bool,
}

fn invalid(code: &'static str, message: &'static str) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

impl RuleInput {
    fn validate(mut self) -> Result<Self, AppError> {
        if self.comment.contains(char::is_control) {
            return Err(invalid("invalid_comment", "备注不能包含控制字符"));
        }
        for value in [
            &mut self.action,
            &mut self.protocol,
            &mut self.port,
            &mut self.source,
            &mut self.comment,
        ] {
            value.truncate(value.trim_end().len());
            value.drain(..value.len() - value.trim_start().len());
        }
        if !matches!(self.action.as_str(), "allow" | "deny") {
            return Err(invalid("invalid_action", "动作只能是 allow 或 deny"));
        }
        if !matches!(self.protocol.as_str(), "tcp" | "udp") {
            return Err(invalid("invalid_protocol", "协议只能是 tcp 或 udp"));
        }
        if self.port.contains(',') || !valid_ports(&self.port, ':') {
            return Err(invalid(
                "invalid_port",
                "端口应为 1–65535 的整数或起止有序的范围，如 8000:9000",
            ));
        }
        if self.source == "*" {
            self.source.clear();
        }
        if !self.source.is_empty() && !valid_source(&self.source) {
            return Err(invalid("invalid_source", "来源必须是 IP 地址或 CIDR 网段"));
        }
        if self.comment.chars().count() > 64 {
            return Err(invalid("invalid_comment", "备注最多 64 个字符"));
        }
        Ok(self)
    }

    fn ufw_args(&self) -> Vec<&str> {
        // UFW 的完整版语法要求 proto 与 from ... to ... port 配套使用。
        let source = if self.source.is_empty() {
            "any"
        } else {
            &self.source
        };
        let mut args = vec![
            self.action.as_str(),
            "proto",
            &self.protocol,
            "from",
            source,
            "to",
            "any",
            "port",
            &self.port,
        ];
        if !self.comment.is_empty() {
            args.extend(["comment", self.comment.as_str()]);
        }
        args
    }

    fn firewalld_arg(&self) -> String {
        let port = self.port.replace(':', "-");
        let protocol = &self.protocol;
        if self.source.is_empty() && self.action == "allow" {
            return format!("--add-port={port}/{protocol}");
        }
        // 不限定来源的拒绝规则不设 family，同时覆盖 IPv4/IPv6。
        let mut rule = String::from("--add-rich-rule=rule");
        if !self.source.is_empty() {
            let family = if self.source.contains(':') {
                "ipv6"
            } else {
                "ipv4"
            };
            rule.push_str(&format!(
                " family=\"{family}\" source address=\"{}\"",
                self.source
            ));
        }
        let action = if self.action == "allow" {
            "accept"
        } else {
            "drop"
        };
        format!("{rule} port port=\"{port}\" protocol=\"{protocol}\" {action}")
    }
}

struct Bins {
    ufw: PathBuf,
    firewalld: PathBuf,
    systemctl: PathBuf,
    nft: PathBuf,
}

impl Bins {
    fn from_env() -> Self {
        let bin = |key, default: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| default.into())
        };
        Self {
            ufw: bin("ZAOOK_UFW_BIN", "ufw"),
            firewalld: bin("ZAOOK_FIREWALLD_BIN", "firewall-cmd"),
            systemctl: bin("ZAOOK_SYSTEMCTL_BIN", "systemctl"),
            nft: bin("ZAOOK_NFT_BIN", "nft"),
        }
    }

    async fn status(&self) -> Status {
        // 优先读取真实编号。verbose 回退时保留空 id，绝不按展示顺序猜测。
        for mode in ["numbered", "verbose"] {
            match run(&self.ufw, &["status", mode]).await {
                Ok(output) => {
                    if let Some(status) = ufw_status(&output) {
                        return status;
                    }
                }
                Err(e) if e.code() == "firewall_command_failed" => continue,
                Err(_) => break,
            }
        }
        let result = run(&self.firewalld, &["--list-all"]).await;
        if let Ok(output) = &result
            && let Some(status) = firewalld_status(output)
        {
            return status;
        }
        // firewalld 停止时 --list-all 失败，--state 常以非零退出并写 stderr。
        if result.is_err_and(|e| e.code() == "firewall_command_failed")
            && let Ok(state) = command(&self.firewalld, &["--state"], TIMEOUT, None).await
            && [state.stdout.as_slice(), state.stderr.as_slice()]
                .iter()
                .any(|s| s.trim_ascii() == b"not running")
        {
            return Status {
                backend: Backend::Firewalld,
                available: true,
                ..Status::default()
            };
        }
        nft::status(&self.nft).await.unwrap_or_default()
    }

    async fn permanent(&self, arg: &str) -> Result<(), AppError> {
        run(&self.firewalld, &["--permanent", arg]).await?;
        self.reload_firewalld().await
    }

    async fn reload_firewalld(&self) -> Result<(), AppError> {
        run(&self.firewalld, &["--reload"]).await?;
        Ok(())
    }

    async fn apply(&self, change: &Change) -> Result<Status, AppError> {
        let _guard = FIREWALL_WRITE_LOCK.lock().await;
        let current = self.status().await;
        if let Change::Delete(id) = change {
            if id.trim().is_empty() || id.contains(char::is_control) {
                return Err(invalid("invalid_rule_id", "规则编号无效"));
            }
            if current.available && !current.rules.iter().any(|r| r.id == *id) {
                return Err(AppError::api(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "防火墙规则不存在，请刷新",
                ));
            }
        }
        if let Change::Add(input) = change {
            crate::security::guard_deny_rule(input)?;
        }
        match (current.backend, change) {
            (Backend::None, _) => {
                return Err(AppError::api(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "firewall_unavailable",
                    "无法读取防火墙，请检查安装与权限",
                ));
            }
            (Backend::Nftables, change) => {
                return nft::apply(&self.nft, current.active, change).await;
            }
            (Backend::Ufw, change) => {
                let args = match change {
                    Change::Add(input) => input.ufw_args(),
                    Change::Delete(id) => vec!["--force", "delete", id],
                    Change::Toggle(true) => vec!["--force", "enable"],
                    Change::Toggle(false) => vec!["disable"],
                    Change::Reload => vec!["reload"],
                };
                run(&self.ufw, &args).await?;
            }
            (Backend::Firewalld, Change::Toggle(enabled)) => {
                let (boot, now) = if *enabled {
                    ("enable", "start")
                } else {
                    ("disable", "stop")
                };
                run(&self.systemctl, &[boot, "firewalld"]).await?;
                run(&self.systemctl, &[now, "firewalld"]).await?;
                if *enabled {
                    self.reload_firewalld().await?;
                }
            }
            (Backend::Firewalld, _) if !current.active => {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "firewalld_inactive",
                    "请先启用 firewalld",
                ));
            }
            (Backend::Firewalld, Change::Add(input)) => {
                self.permanent(&input.firewalld_arg()).await?
            }
            (Backend::Firewalld, Change::Delete(id)) => {
                let arg = match id.split_once(':') {
                    Some((kind @ ("port" | "service"), value)) => {
                        format!("--remove-{kind}={value}")
                    }
                    Some(("rich", value)) => format!("--remove-rich-rule={value}"),
                    _ => return Err(invalid("invalid_rule_id", "规则标识无效")),
                };
                self.permanent(&arg).await?;
            }
            (Backend::Firewalld, Change::Reload) => self.reload_firewalld().await?,
        }
        Ok(self.status().await)
    }
}

const TIMEOUT: Duration = Duration::from_secs(10);

async fn command(
    bin: &Path,
    args: &[&str],
    limit: Duration,
    input: Option<&[u8]>,
) -> Result<Output, AppError> {
    use tokio::io::AsyncWriteExt;

    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cmd = tokio::process::Command::from(cmd);
    tokio::time::timeout(limit, async {
        let mut child = cmd.kill_on_drop(true).spawn()?;
        if let Some(input) = input {
            child.stdin.take().unwrap().write_all(input).await?;
        }
        child.wait_with_output().await
    })
    .await
    .map_err(|_| {
        AppError::api(
            StatusCode::GATEWAY_TIMEOUT,
            "firewall_timeout",
            "防火墙命令执行超时",
        )
    })?
    .map_err(|_| {
        AppError::api(
            StatusCode::SERVICE_UNAVAILABLE,
            "firewall_unavailable",
            "无法执行防火墙命令",
        )
    })
}

async fn run(bin: &Path, args: &[&str]) -> Result<String, AppError> {
    checked_output(command(bin, args, TIMEOUT, None).await?)
}

fn checked_output(output: Output) -> Result<String, AppError> {
    if !output.status.success() {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "firewall_command_failed",
            "防火墙命令执行失败，请检查服务状态与权限",
        ));
    }
    Ok(String::from_utf8(output.stdout)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

// 模块注册表是同步接口，调用方可能已经在 Tokio 工作线程中，不能嵌套 block_on。
pub(crate) fn health_summary() -> Option<String> {
    std::thread::Builder::new()
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            let status = runtime.block_on(Bins::from_env().status());
            let name = match status.backend {
                Backend::Ufw => "UFW",
                Backend::Firewalld => "firewalld",
                Backend::Nftables => "nftables · zaook_filter",
                Backend::None => return None,
            };
            let state = if status.active {
                "已启用"
            } else {
                "未启用"
            };
            Some(format!("{name} · {state}"))
        })
        .ok()?
        .join()
        .ok()?
}

enum Change {
    Add(RuleInput),
    Delete(String),
    Toggle(bool),
    Reload,
}

async fn list(_access: FileAccess) -> Reply {
    Ok(Json(ApiResponse {
        data: Bins::from_env().status().await,
    }))
}

async fn write(
    access: FileAccess,
    action: &'static str,
    change: Result<Change, AppError>,
) -> Reply {
    // 即使启停防火墙中断了请求连接，也要执行完命令并记录审计。
    tokio::spawn(async move {
        let started = Instant::now();
        let mut detail = json!({});
        let mut target = String::from("firewall");
        let result = match change {
            Err(e) => Err(e),
            Ok(change) => {
                match &change {
                    Change::Add(input) => {
                        let source = if input.source.is_empty() {
                            "*"
                        } else {
                            &input.source
                        };
                        target = format!(
                            "{} {}/{} from {source}",
                            input.action, input.port, input.protocol
                        );
                        detail["comment"] = json!(sanitize_text(&input.comment));
                    }
                    Change::Delete(id) => target = sanitize_text(id),
                    Change::Toggle(enabled) => detail["enabled"] = json!(enabled),
                    Change::Reload => {}
                }
                Bins::from_env().apply(&change).await
            }
        };
        let data = access
            .audited(action, &target, detail, started, result)
            .await?;
        Ok(Json(ApiResponse { data }))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn add(access: FileAccess, payload: Result<Json<RuleInput>, JsonRejection>) -> Reply {
    let change = json_body(payload)
        .and_then(RuleInput::validate)
        .map(Change::Add);
    write(access, "firewall.rule.add", change).await
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<String>) -> Reply {
    write(access, "firewall.rule.delete", Ok(Change::Delete(id))).await
}

async fn toggle(access: FileAccess, payload: Result<Json<Toggle>, JsonRejection>) -> Reply {
    write(
        access,
        "firewall.toggle",
        json_body(payload).map(|t| Change::Toggle(t.enabled)),
    )
    .await
}

async fn reload(access: FileAccess) -> Reply {
    write(access, "firewall.reload", Ok(Change::Reload)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn input() -> RuleInput {
        RuleInput {
            action: " allow ".into(),
            protocol: " tcp ".into(),
            port: " 80 ".into(),
            source: " * ".into(),
            comment: " 生产 Web ".into(),
        }
    }

    #[test]
    fn trims_and_validates_single_ports_ranges_and_enums() {
        let rule = input().validate().unwrap();
        assert_eq!(
            rule.ufw_args(),
            [
                "allow",
                "proto",
                "tcp",
                "from",
                "any",
                "to",
                "any",
                "port",
                "80",
                "comment",
                "生产 Web"
            ]
        );
        for port in ["1", "65535", "1:65535", "8000:8000"] {
            RuleInput {
                port: port.into(),
                ..input()
            }
            .validate()
            .unwrap();
        }
        for port in [
            "", "0", "+1", "-1", "65536", "0:80", "80:79", "80:65536", ":90", "80:", "1:2:3",
            "22,80", "80/tcp", "80;id", "1: 2",
        ] {
            assert_eq!(
                RuleInput {
                    port: port.into(),
                    ..input()
                }
                .validate()
                .unwrap_err()
                .code(),
                "invalid_port"
            );
        }
        for (action, protocol) in [
            ("reject", "tcp"),
            ("ALLOW", "udp"),
            ("allow", "any"),
            ("deny", "UDP"),
            ("", "tcp"),
        ] {
            assert!(
                RuleInput {
                    action: action.into(),
                    protocol: protocol.into(),
                    ..input()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn validates_networks_and_unicode_comments() {
        for source in [
            "",
            "*",
            " 192.0.2.1 ",
            "0.0.0.0/0",
            "10.0.0.1/32",
            "::",
            "::/0",
            "2001:db8::1/128",
        ] {
            RuleInput {
                source: source.into(),
                comment: "界".repeat(64),
                ..input()
            }
            .validate()
            .unwrap();
        }
        for source in [
            "any",
            "localhost",
            "--help",
            "1.2.3.256",
            "1.2.3.4/33",
            "1.2.3.4/",
            "1.2.3.4/+1",
            "::/129",
            "fe80::1%eth0",
            "::/1/2",
        ] {
            assert_eq!(
                RuleInput {
                    source: source.into(),
                    ..input()
                }
                .validate()
                .unwrap_err()
                .code(),
                "invalid_source"
            );
        }
        for comment in [
            "界".repeat(65),
            "a\nb".into(),
            "a\t".into(),
            "\0".into(),
            "a\u{7f}".into(),
        ] {
            assert_eq!(
                RuleInput { comment, ..input() }
                    .validate()
                    .unwrap_err()
                    .code(),
                "invalid_comment"
            );
        }
    }

    #[test]
    fn reads_ufw_numbers_comments_and_ipv6_without_guessing_ids() {
        let data = ufw_status(
            "Status: active\nDefault: deny (incoming), allow (outgoing)\n\
            [ 2] 22/tcp ALLOW IN Anywhere # ssh # home\n\
            [12] 8000:9000/udp (v6) DENY IN Anywhere (v6) # test\n\
            [13] 443 ALLOW 2001:db8::/64\n",
        )
        .unwrap();
        assert_eq!(data.default_incoming.as_deref(), Some("deny"));
        assert_eq!(data.rules[0].comment, "ssh # home");
        assert_eq!(data.rules[0].source, "Anywhere");
        assert_eq!(
            serde_json::to_value(&data.rules[1]).unwrap(),
            json!({
                "id":"12","action":"deny","port":"8000:9000","protocol":"udp","source":"Anywhere (v6)","comment":"test"
            })
        );
        assert_eq!(data.rules[2].protocol, "");
        assert_eq!(data.rules[2].source, "2001:db8::/64");
        let data = ufw_status("Status: active\nOpenSSH ALLOW IN Anywhere").unwrap();
        assert_eq!(data.rules[0].id, "");
        assert_eq!(data.rules[0].port, "");
        assert!(!ufw_status("Status: inactive").unwrap().active);
        assert!(ufw_status("permission denied").is_none());
    }

    #[test]
    fn firewalld_services_and_rich_rules_keep_exact_keys() {
        let rich = r#"rule family="ipv6" source address="2001:db8::/64" port port="80-90" protocol="tcp" drop"#;
        let data = firewalld_status(&format!("public (active)\n  sources: 10.0.0.1\n  services: http ssh\n  ports: 80/tcp\n  rich rules:\n    {rich}\n")).unwrap();
        assert_eq!(data.rules.len(), 4);
        assert_eq!(data.rules[0].id, "service:http");
        assert_eq!(data.rules[0].port, "http");
        assert_eq!(data.rules[2].id, "port:80/tcp");
        assert_eq!(data.rules[3].id, format!("rich:{rich}"));
        assert_eq!(data.rules[3].action, "deny");
        assert_eq!(data.rules[3].source, "2001:db8::/64");
        assert_eq!(data.rules[3].port, "80-90");
        assert!(firewalld_status("unknown").is_none());
    }

    #[test]
    fn firewalld_never_widens_a_scoped_allow_or_opens_a_denied_port() {
        assert_eq!(
            input().validate().unwrap().firewalld_arg(),
            "--add-port=80/tcp"
        );
        let mut rule = RuleInput {
            action: "deny".into(),
            port: "8000:9000".into(),
            protocol: "udp".into(),
            ..input()
        }
        .validate()
        .unwrap();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule port port="8000-9000" protocol="udp" drop"#
        );
        rule.source = "2001:db8::/32".into();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule family="ipv6" source address="2001:db8::/32" port port="8000-9000" protocol="udp" drop"#
        );
        rule.action = "allow".into();
        rule.source = "192.0.2.1".into();
        assert_eq!(
            rule.firewalld_arg(),
            r#"--add-rich-rule=rule family="ipv4" source address="192.0.2.1" port port="8000-9000" protocol="udp" accept"#
        );
    }

    #[tokio::test]
    async fn command_timeout_and_failures_do_not_expose_output() {
        let dir = env::temp_dir().join(format!("zaook-fw-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let bin = dir.join("fake");
        fs::write(&bin, "#!/bin/sh\nif [ \"$1\" = slow ]; then exec sleep 2; fi\necho secret=value >&2; exit 1\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            command(&bin, &["slow"], Duration::from_millis(40), None)
                .await
                .unwrap_err()
                .code(),
            "firewall_timeout"
        );
        let err = run(&bin, &[]).await.unwrap_err();
        assert_eq!(err.code(), "firewall_command_failed");
        assert!(!err.to_string().contains("value"));
        let bins = Bins {
            ufw: bin,
            firewalld: dir.join("missing"),
            systemctl: dir.join("missing"),
            nft: dir.join("missing"),
        };
        let status = bins.status().await;
        assert!(!status.available && !status.active && status.rules.is_empty());
        assert_eq!(
            bins.apply(&Change::Reload).await.unwrap_err().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
