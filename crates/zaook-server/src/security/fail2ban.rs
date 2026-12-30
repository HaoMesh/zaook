//! Fail2ban 可视化与手动封禁 / 解封。只通过固定 argv 调用 `fail2ban-client`，绝不经过 shell。
use std::{
    env,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};

use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use super::{CMD_TIMEOUT, GUARD_MESSAGE, bad_request, invalid, protected_reason, ssh_client_ips};
use crate::{
    api::{ApiResponse, FileAccess},
    error::AppError,
};

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(super) struct Fail2banJail {
    pub name: String,
    pub currently_failed: u64,
    pub total_failed: u64,
    pub currently_banned: u64,
    pub total_banned: u64,
    pub banned_ips: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Fail2banStatus {
    pub available: bool,
    pub active: bool,
    pub detail: String,
    pub jails: Vec<Fail2banJail>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fail2banIpBody {
    pub jail: String,
    pub ip: String,
}

fn bin() -> PathBuf {
    env::var_os("ZAOOK_FAIL2BAN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "fail2ban-client".into())
}

fn valid_jail(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_body(body: &Fail2banIpBody) -> Result<(String, IpAddr), AppError> {
    let jail = body.jail.trim();
    if !valid_jail(jail) {
        return Err(invalid(
            "invalid_jail",
            "Jail 名称仅支持字母、数字、. _ -，最长 64 位",
        ));
    }
    let ip = body
        .ip
        .trim()
        .parse::<IpAddr>()
        .map_err(|_| invalid("invalid_ban_ip", "请输入单个有效的 IPv4 或 IPv6 地址"))?;
    Ok((jail.to_owned(), ip))
}

fn guard_ban(ip: IpAddr, access_ip: &str) -> Result<(), AppError> {
    let mut clients = ssh_client_ips();
    if let Ok(current) = access_ip.parse::<IpAddr>()
        && !clients.contains(&current)
    {
        clients.push(current);
    }
    if protected_reason(ip, &clients).is_some() {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "lockout_guard",
            GUARD_MESSAGE,
        ));
    }
    Ok(())
}

async fn run(bin: &Path, args: &[&str]) -> Result<String, AppError> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = timeout(CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            AppError::api(
                StatusCode::GATEWAY_TIMEOUT,
                "fail2ban_timeout",
                "Fail2ban 命令执行超时",
            )
        })?
        .map_err(|_| unavailable())?;
    if !output.status.success() {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "fail2ban_command_failed",
            "Fail2ban 命令执行失败，请检查服务状态与权限",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn unavailable() -> AppError {
    AppError::api(
        StatusCode::SERVICE_UNAVAILABLE,
        "fail2ban_unavailable",
        "未检测到 fail2ban-client，请确认已安装 Fail2ban 且具备访问权限",
    )
}

fn after_label<'a>(output: &'a str, label: &str) -> Option<&'a str> {
    output
        .lines()
        .find_map(|line| line.split_once(label).map(|(_, rest)| rest.trim()))
}

fn number_after(output: &str, label: &str) -> u64 {
    after_label(output, label)
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// 解析 `fail2ban-client status` 的 Jail 列表。
fn parse_jail_list(output: &str) -> Vec<String> {
    let mut jails: Vec<String> = after_label(output, "Jail list:")
        .unwrap_or("")
        .split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|name| valid_jail(name))
        .map(str::to_owned)
        .collect();
    jails.dedup();
    jails
}

/// 解析 `fail2ban-client status <jail>`。
fn parse_jail(name: &str, output: &str) -> Fail2banJail {
    let banned_ips: Vec<String> = after_label(output, "Banned IP list:")
        .unwrap_or("")
        .split_whitespace()
        .filter(|s| s.parse::<IpAddr>().is_ok())
        .map(str::to_owned)
        .collect();
    Fail2banJail {
        name: name.to_owned(),
        currently_failed: number_after(output, "Currently failed:"),
        total_failed: number_after(output, "Total failed:"),
        currently_banned: number_after(output, "Currently banned:"),
        total_banned: number_after(output, "Total banned:"),
        banned_ips,
    }
}

async fn collect(bin: &Path) -> Fail2banStatus {
    let overview = match run(bin, &["status"]).await {
        Ok(text) => text,
        Err(err) => {
            let missing = err.code() == "fail2ban_unavailable";
            return Fail2banStatus {
                available: !missing,
                active: false,
                detail: if missing {
                    "未检测到 fail2ban-client，请安装 Fail2ban".into()
                } else {
                    "Fail2ban 服务未运行或无权限访问，请检查 fail2ban 服务".into()
                },
                jails: Vec::new(),
            };
        }
    };
    let mut jails = Vec::new();
    for name in parse_jail_list(&overview).into_iter().take(128) {
        if let Ok(text) = run(bin, &["status", &name]).await {
            jails.push(parse_jail(&name, &text));
        } else {
            jails.push(Fail2banJail {
                name,
                ..Default::default()
            });
        }
    }
    Fail2banStatus {
        available: true,
        active: true,
        detail: format!("Fail2ban 运行中，共 {} 个 Jail", jails.len()),
        jails,
    }
}

fn reply(value: impl Serialize) -> Json<ApiResponse<Value>> {
    Json(ApiResponse {
        data: serde_json::to_value(value).unwrap_or(json!({})),
    })
}

pub(super) async fn status(_access: FileAccess) -> Json<ApiResponse<Value>> {
    reply(collect(&bin()).await)
}

async fn mutate(
    access: FileAccess,
    payload: Result<Json<Fail2banIpBody>, JsonRejection>,
    action: &'static str,
    verb: &'static str,
    guard: bool,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result = async {
        let Json(body) = payload.map_err(bad_request)?;
        let (jail, ip) = validate_body(&body)?;
        target = format!("{jail}:{ip}");
        detail = json!({"jail": jail, "ip": ip.to_string()});
        if guard {
            guard_ban(ip, &access.ip)?;
        }
        let ip_text = ip.to_string();
        let out = run(&bin(), &["set", &jail, verb, &ip_text]).await?;
        Ok::<_, AppError>(reply(
            json!({"jail": jail, "ip": ip_text, "result": out.trim()}),
        ))
    }
    .await;
    access
        .audited(action, &target, detail, started, result)
        .await
}

pub(super) async fn ban_ip(
    access: FileAccess,
    payload: Result<Json<Fail2banIpBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    mutate(access, payload, "firewall.fail2ban.ban", "banip", true).await
}

pub(super) async fn unban_ip(
    access: FileAccess,
    payload: Result<Json<Fail2banIpBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    mutate(access, payload, "firewall.fail2ban.unban", "unbanip", false).await
}

pub(super) async fn reload(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let result = run(&bin(), &["reload"])
        .await
        .map(|out| reply(json!({"result": out.trim()})));
    access
        .audited(
            "firewall.fail2ban.reload",
            "fail2ban",
            json!({}),
            started,
            result,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERVIEW: &str = "Status\n|- Number of jail:\t2\n`- Jail list:\tsshd, nginx-http-auth\n";
    const JAIL: &str = "Status for the jail: sshd\n|- Filter\n|  |- Currently failed:\t3\n|  |- Total failed:\t42\n|  `- File list:\t/var/log/auth.log\n`- Actions\n   |- Currently banned:\t2\n   |- Total banned:\t7\n   `- Banned IP list:\t203.0.113.5 2001:db8::1\n";

    #[test]
    fn parses_overview_and_jail() {
        assert_eq!(parse_jail_list(OVERVIEW), ["sshd", "nginx-http-auth"]);
        let jail = parse_jail("sshd", JAIL);
        assert_eq!(jail.currently_failed, 3);
        assert_eq!(jail.total_failed, 42);
        assert_eq!(jail.currently_banned, 2);
        assert_eq!(jail.total_banned, 7);
        assert_eq!(jail.banned_ips, ["203.0.113.5", "2001:db8::1"]);
        assert!(parse_jail_list("Status\n`- Jail list:\t\n").is_empty());
    }

    #[test]
    fn validates_input() {
        assert!(valid_jail("sshd-1.a_b"));
        for bad in ["", "a b", "a;b", "../x", &"a".repeat(65)] {
            assert!(!valid_jail(bad), "{bad}");
        }
        let body = |jail: &str, ip: &str| Fail2banIpBody {
            jail: jail.into(),
            ip: ip.into(),
        };
        assert!(validate_body(&body("sshd", "203.0.113.5")).is_ok());
        assert!(validate_body(&body("sshd", "1.2.3.0/24")).is_err());
        assert!(validate_body(&body("sshd;x", "1.2.3.4")).is_err());
    }

    #[test]
    fn anti_lockout_rejects_protected_and_current_client() {
        for ip in ["127.0.0.1", "::1", "192.168.1.10", "10.1.2.3"] {
            let err = guard_ban(ip.parse().unwrap(), "203.0.113.9").unwrap_err();
            assert_eq!(err.code(), "lockout_guard", "{ip}");
        }
        let err = guard_ban("203.0.113.9".parse().unwrap(), "203.0.113.9").unwrap_err();
        assert_eq!(err.code(), "lockout_guard");
        assert!(guard_ban("198.51.100.7".parse().unwrap(), "203.0.113.9").is_ok());
    }

    #[tokio::test]
    async fn missing_binary_is_unavailable() {
        let status = collect(Path::new("/nonexistent/zaook-fail2ban-client")).await;
        assert!(!status.available);
        assert!(!status.active);
        assert!(status.jails.is_empty());
        let err = run(Path::new("/nonexistent/zaook-fail2ban-client"), &["status"])
            .await
            .unwrap_err();
        assert_eq!(err.code(), "fail2ban_unavailable");
    }
}
