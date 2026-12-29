//! 防火墙探测、状态读取和经审计的 UFW / firewalld 操作。
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use rust_i18n::t;
use serde::Serialize;
use serde_json::json;
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex, time::timeout};

use super::{
    Reply,
    firewalld::{parse_firewalld, parse_zones},
    nft::parse_nft,
    ok,
    rules::{CommandSpec, FirewallRule, RuleError, RuleRequest, valid_zone},
    ufw::parse_ufw,
};
use crate::{
    api::{FileAccess, json_body},
    audit::sanitize_text,
    error::AppError,
};

const OUTPUT_LIMIT: usize = 64 * 1024;
pub(crate) static WRITE_LOCK: Mutex<()> = Mutex::const_new(());

pub(super) enum Firewall {
    Ufw(PathBuf),
    Firewalld(PathBuf),
    Nftables(PathBuf),
    Iptables(PathBuf),
    None,
}

impl Firewall {
    pub fn detect() -> Self {
        let path = env::var_os("PATH").unwrap_or_default();
        Self::probe(|name| {
            std::iter::once(PathBuf::from("/usr/sbin"))
                .chain(env::split_paths(&path))
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(name))
                .find(|bin| {
                    fs::metadata(bin)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        })
    }

    pub fn probe(mut find: impl FnMut(&str) -> Option<PathBuf>) -> Self {
        find("ufw")
            .map(Self::Ufw)
            .or_else(|| find("firewall-cmd").map(Self::Firewalld))
            .or_else(|| find("nft").map(Self::Nftables))
            .or_else(|| find("iptables").map(Self::Iptables))
            .unwrap_or(Self::None)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Ufw(_) => "ufw",
            Self::Firewalld(_) => "firewalld",
            Self::Nftables(_) => "nftables",
            Self::Iptables(_) => "iptables",
            Self::None => "none",
        }
    }
}

// 截断后继续排空管道，避免子进程阻塞在 write。
pub(super) async fn capture(mut pipe: impl AsyncReadExt + Unpin) -> io::Result<String> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take(OUTPUT_LIMIT as u64)
        .read_to_end(&mut bytes)
        .await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    let mut text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    text.truncate(text.floor_char_boundary(OUTPUT_LIMIT));
    Ok(text)
}

fn excerpt(output: &str) -> String {
    sanitize_text(output.trim()).chars().take(2000).collect()
}

#[derive(Debug)]
pub(super) enum FirewallError {
    Command(String),
    Message(String),
}

fn command_failed(detail: &str) -> String {
    t!("network.command_failed", detail = detail).to_string()
}

impl From<FirewallError> for AppError {
    fn from(error: FirewallError) -> Self {
        let api = |message| Self::api(StatusCode::BAD_GATEWAY, "network_command_failed", message);
        match error {
            FirewallError::Command(detail) => {
                api(command_failed(&detail)).with_detail(json!({"stderr": detail}))
            }
            FirewallError::Message(message) => api(message),
        }
    }
}

async fn run(bin: &Path, args: &[impl AsRef<OsStr>]) -> Result<String, FirewallError> {
    let mut child = Command::new(bin)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| FirewallError::Command(excerpt(&e.to_string())))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let result = timeout(Duration::from_secs(8), async {
        tokio::try_join!(child.wait(), capture(stdout), capture(stderr))
    })
    .await;
    match result {
        Ok(Ok((status, stdout, _))) if status.success() => Ok(stdout),
        Ok(Ok((status, stdout, stderr))) => {
            let detail = if !stderr.trim().is_empty() {
                stderr
            } else if !stdout.trim().is_empty() {
                stdout
            } else {
                status.to_string()
            };
            Err(FirewallError::Command(excerpt(&detail)))
        }
        Ok(Err(e)) => Err(FirewallError::Command(excerpt(&e.to_string()))),
        Err(_) => Err(FirewallError::Message(
            t!("network.command_timeout").to_string(),
        )),
    }
}

#[derive(Serialize)]
pub(super) struct FirewallStatus {
    backend: &'static str,
    available: bool,
    active: bool,
    can_manage: bool,
    message: String,
    zone: Option<String>,
    zones: Vec<String>,
    raw: Option<String>,
    rules: Vec<FirewallRule>,
}

pub(super) fn iptables_rules(raw: &str) -> Vec<FirewallRule> {
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .map(|(i, line)| {
            let mut fields = line.split_ascii_whitespace();
            let action = if line.starts_with("-P ") {
                fields.nth(2)
            } else {
                fields.find(|s| *s == "-j").and_then(|_| fields.next())
            };
            FirewallRule {
                id: (i + 1).to_string(),
                action: action.unwrap_or_default().into(),
                raw: line.into(),
                ..Default::default()
            }
        })
        .collect()
}

impl Firewall {
    async fn read(
        &self,
        status: &mut FirewallStatus,
        mut run: impl AsyncFnMut(&Path, &[&str]) -> Result<String, FirewallError>,
    ) -> Result<(), FirewallError> {
        let raw = match self {
            Self::Ufw(bin) => {
                let verbose = run(bin, &["status", "verbose"]).await;
                let numbered = run(bin, &["status", "numbered"]).await;
                let (raw, ids) = match (verbose, numbered) {
                    (Ok(raw), ids) => (raw, ids.unwrap_or_default()),
                    (Err(_), Ok(raw)) => (raw, String::new()),
                    (Err(message), Err(_)) => return Err(message),
                };
                (status.active, status.rules) = parse_ufw(&raw, &ids).ok_or_else(|| {
                    FirewallError::Message(t!("network.ufw_unrecognized").to_string())
                })?;
                status.can_manage = true;
                raw
            }
            Self::Firewalld(bin) => {
                // 守护进程停止时 --state 通常以非零状态退出，仍可通过 systemctl 启用。
                status.can_manage = true;
                let state = match run(bin, &["--state"]).await {
                    Err(FirewallError::Command(detail)) if detail == "not running" => detail,
                    result => result?,
                };
                status.active = state.trim() == "running";
                if let Ok(zones) = run(bin, &["--get-zones"]).await {
                    status.zones = parse_zones(&zones);
                }
                if status.zone.is_none()
                    && let Ok(default) = run(bin, &["--get-default-zone"]).await
                    && valid_zone(default.trim())
                {
                    status.zone = Some(default.trim().to_owned());
                }
                if !status.active {
                    return Ok(());
                }
                let raw = if let Some(zone) = &status.zone {
                    run(bin, &[&format!("--zone={zone}"), "--list-all"]).await?
                } else {
                    let raw = run(bin, &["--list-all"]).await?;
                    status.zone = raw
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().next())
                        .filter(|name| valid_zone(name))
                        .map(str::to_owned);
                    raw
                };
                status.rules = parse_firewalld(&raw);
                raw
            }
            Self::Nftables(bin) => {
                let raw = match run(bin, &["-a", "list", "ruleset"]).await {
                    Ok(raw) => raw,
                    Err(_) => run(bin, &["list", "ruleset"]).await?,
                };
                status.active = !raw.trim().is_empty();
                status.rules = parse_nft(&raw);
                raw
            }
            Self::Iptables(bin) => {
                let raw = run(bin, &["-S"]).await?;
                status.rules = iptables_rules(&raw);
                status.active = !status.rules.is_empty();
                raw
            }
            Self::None => {
                return Err(FirewallError::Message(
                    t!("network.firewall_missing").to_string(),
                ));
            }
        };
        status.raw = Some(raw);
        Ok(())
    }

    pub async fn status(&self) -> FirewallStatus {
        self.status_with(async |bin, args| run(bin, args).await)
            .await
    }

    pub(super) async fn status_in_zone(
        &self,
        zone: Option<&str>,
    ) -> Result<FirewallStatus, RuleError> {
        let (Self::Firewalld(_), Some(zone)) = (self, zone) else {
            return Ok(self.status().await);
        };
        if !valid_zone(zone) {
            return Err(RuleError::Invalid);
        }
        Ok(self
            .status_in_zone_with(Some(zone), async |bin, args| run(bin, args).await)
            .await)
    }

    pub(super) async fn status_with(
        &self,
        run: impl AsyncFnMut(&Path, &[&str]) -> Result<String, FirewallError>,
    ) -> FirewallStatus {
        self.status_in_zone_with(None, run).await
    }

    pub(super) async fn status_in_zone_with(
        &self,
        zone: Option<&str>,
        run: impl AsyncFnMut(&Path, &[&str]) -> Result<String, FirewallError>,
    ) -> FirewallStatus {
        let mut status = FirewallStatus {
            backend: self.name(),
            available: !matches!(self, Self::None),
            active: false,
            can_manage: false,
            message: String::new(),
            zone: zone.map(str::to_owned),
            zones: Vec::new(),
            raw: None,
            rules: Vec::new(),
        };
        status.message = match self.read(&mut status, run).await {
            Ok(()) if status.active => t!("network.firewall_active").to_string(),
            Ok(()) => t!("network.firewall_inactive").to_string(),
            Err(FirewallError::Command(detail)) => command_failed(&detail),
            Err(FirewallError::Message(message)) => message,
        };
        status
    }
}

impl From<RuleError> for AppError {
    fn from(error: RuleError) -> Self {
        match error {
            RuleError::Confirmation => Self::api(
                StatusCode::CONFLICT,
                "confirm_required",
                t!("network.confirm_required"),
            ),
            RuleError::Unsupported => Self::api(
                StatusCode::CONFLICT,
                "firewall_unsupported",
                t!("network.firewall_unsupported"),
            ),
            RuleError::Invalid => Self::api(
                StatusCode::BAD_REQUEST,
                "firewall_invalid_rule",
                t!("network.firewall_invalid_rule"),
            ),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Changed {
    ok: bool,
    message: String,
    firewall: FirewallStatus,
}

pub(super) async fn execute(
    commands: Vec<CommandSpec<'_>>,
    mut run: impl AsyncFnMut(&Path, &[String]) -> Result<String, FirewallError>,
) -> Result<String, AppError> {
    let mut output = String::new();
    for (bin, args) in commands {
        output = run(bin, &args).await?;
    }
    Ok(output)
}

async fn apply(tool: &Firewall, body: &RuleRequest) -> Result<Changed, AppError> {
    let commands = body.commands(tool)?;
    let _guard = WRITE_LOCK.lock().await;
    let output = execute(commands, run).await?;
    let message = if matches!(tool, Firewall::Firewalld(_))
        && !matches!(body.action(), "enable" | "disable")
    {
        t!("network.firewalld_reloaded").to_string()
    } else if output.trim().is_empty() {
        t!("network.changed").to_string()
    } else {
        t!("network.changed_detail", detail = excerpt(&output)).to_string()
    };
    Ok(Changed {
        ok: true,
        message,
        firewall: tool.status_in_zone(body.zone.as_deref()).await?,
    })
}

pub(super) async fn change(
    access: FileAccess,
    payload: Result<Json<RuleRequest>, JsonRejection>,
) -> Reply<Changed> {
    let request = json_body(payload);
    // 与 Docker 一致，客户端断开后仍完成变更和审计；校验失败同样记录。
    tokio::spawn(async move {
        let started = Instant::now();
        let tool = Firewall::detect();
        let result = match &request {
            Ok(body) => apply(&tool, body).await,
            Err(_) => Err(RuleError::Invalid.into()),
        };
        let body = request.unwrap_or_default();
        let action = format!("network.firewall.{}", body.action());
        let target = body
            .id
            .as_deref()
            .or(body.port.as_deref())
            .or(body.service.as_deref())
            .unwrap_or(tool.name());
        let detail = json!({
            "port": body.port,
            "protocol": body.protocol,
            "source": body.source,
            "id": body.id,
            "zone": body.zone,
            "service": body.service,
            "backend": tool.name(),
        });
        ok(access
            .audited(&action, target, detail, started, result)
            .await?)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}
