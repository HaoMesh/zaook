//! 安全加固闭环：登录 / SSH 爆破联动封禁、防误锁校验、端口转发与安全体检。
//!
//! 所有自动封禁默认只生成「待确认计划」（dry-run），不会在无人确认时改写系统防火墙；
//! 确认应用的规则以及手动封禁均需先通过本机 / 局域网 / 当前 SSH 客户端防误锁校验。

use std::{
    collections::BTreeMap,
    env, fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{delete, get, patch, post},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess, PANEL_PORT, json_body},
    audit::{sanitize_text, write_audit},
    auth::{now_unix, verify_password},
    db::Db,
    error::AppError,
    firewall::{Backend, RuleInput, status_snapshot},
};

mod crowdsec;
mod docker_guard;
mod fail2ban;
mod findings;
mod geoip;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/firewall/ip-bans", get(list_bans).post(create_ban))
        .route(
            "/firewall/ip-bans/{id}",
            delete(delete_ban).post(confirm_ban),
        )
        .route(
            "/firewall/forwards",
            get(list_forwards).post(create_forward),
        )
        .route("/firewall/forwards/{id}", delete(delete_forward))
        .route(
            "/firewall/docker-guard",
            get(docker_guard::get).put(docker_guard::put),
        )
        .route("/firewall/fail2ban", get(fail2ban::status))
        .route("/firewall/fail2ban/ban", post(fail2ban::ban_ip))
        .route("/firewall/fail2ban/unban", post(fail2ban::unban_ip))
        .route("/firewall/fail2ban/reload", post(fail2ban::reload))
        .route("/firewall/geoip", get(geoip::get).put(geoip::put))
        .route("/firewall/geoip/import", post(geoip::import_zone))
        .route("/security/crowdsec", get(crowdsec::status))
        .route("/security/scan", post(run_scan))
        .route("/security/scans", get(list_scans))
        .route("/security/scans/{id}", get(get_scan))
        .route("/security/findings", get(findings::list))
        .route("/security/findings/export", get(findings::export))
        .route("/security/findings/{id}", patch(findings::update))
        .route("/security/findings/{id}/retest", post(findings::retest))
        .route("/ssh/login-failures", get(ssh_login_failures))
}

fn invalid(code: &'static str, message: &'static str) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

fn bad_request(_: JsonRejection) -> AppError {
    invalid("bad_request", "请求内容格式错误，请检查字段及数值范围")
}

const GUARD_MESSAGE: &str = "防误锁校验已拦截：禁止封禁回环地址、本机局域网或当前 SSH 客户端 IP";

/// 当前 SSH 会话的客户端来源 IP（由 sshd 注入环境变量）。
pub(crate) fn ssh_client_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    for key in ["SSH_CLIENT", "SSH_CONNECTION", "ZAOOK_TEST_SSH_CLIENT"] {
        let Ok(value) = env::var(key) else { continue };
        if let Some(first) = value.split_whitespace().next()
            && let Ok(ip) = first.parse::<IpAddr>()
            && !out.contains(&ip)
        {
            out.push(ip);
        }
    }
    out
}

fn v4_is_protected(v4: Ipv4Addr) -> bool {
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 0x40)
}

fn v6_is_protected(v6: Ipv6Addr) -> bool {
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
        || v6.is_multicast()
        || v6.to_ipv4_mapped().is_some_and(v4_is_protected)
}

pub(crate) fn protected_reason(ip: IpAddr, clients: &[IpAddr]) -> Option<&'static str> {
    let local = match ip {
        IpAddr::V4(v4) => v4_is_protected(v4),
        IpAddr::V6(v6) => v6_is_protected(v6),
    };
    if local {
        return Some("local_or_loopback");
    }
    if clients.contains(&ip) {
        return Some("ssh_client");
    }
    None
}

/// 供防火墙写操作复用的来源防误锁校验：拒绝覆盖受保护地址的 IP / CIDR。
pub(crate) fn guard_source(source: &str) -> Result<(), AppError> {
    if matches!(source, "" | "*" | "0.0.0.0/0" | "::/0") {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "lockout_guard",
            GUARD_MESSAGE,
        ));
    }
    let (address, prefix) = match source.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (source, None),
    };
    let Ok(ip) = address.parse::<IpAddr>() else {
        return Ok(());
    };
    let clients = ssh_client_ips();
    let blocked = match prefix {
        None => protected_reason(ip, &clients).is_some(),
        Some(bits) => {
            let Ok(len) = bits.parse::<u8>() else {
                return Ok(());
            };
            let max = if ip.is_ipv4() { 32 } else { 128 };
            if len > max {
                return Ok(());
            }
            protected_probes(&clients)
                .iter()
                .any(|probe| cidr_contains(ip, len, *probe))
        }
    };
    if blocked {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "lockout_guard",
            GUARD_MESSAGE,
        ));
    }
    Ok(())
}

fn cidr_contains(network: IpAddr, prefix: u8, target: IpAddr) -> bool {
    match (network, target) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let mask = if prefix == 0 {
                u128::MAX
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

fn protected_probes(clients: &[IpAddr]) -> Vec<IpAddr> {
    let mut probes = vec![
        "127.0.0.1".parse().unwrap(),
        "10.0.0.1".parse().unwrap(),
        "172.16.0.1".parse().unwrap(),
        "192.168.1.1".parse().unwrap(),
        "169.254.1.1".parse().unwrap(),
        "100.64.0.1".parse().unwrap(),
        "::1".parse().unwrap(),
        "fc00::1".parse().unwrap(),
        "fe80::1".parse().unwrap(),
    ];
    for ip in clients {
        if !probes.contains(ip) {
            probes.push(*ip);
        }
    }
    probes
}

/// 防止在防火墙规则层写全局拒绝 SSH / 面板端口或拒绝本机网段。
pub(crate) fn guard_deny_rule(input: &RuleInput) -> Result<(), AppError> {
    if input.action != "deny" {
        return Ok(());
    }
    guard_source(&input.source)?;
    if input.source.is_empty() {
        let ssh_port = crate::ssh::current_settings().map(|s| s.port).unwrap_or(22);
        let panel_port = PANEL_PORT.load(Ordering::Relaxed);
        let blocked = [ssh_port, panel_port].iter().any(|port| {
            let text = port.to_string();
            input.port == text
                || input.port.split_once(':').is_some_and(|(a, b)| {
                    a.parse::<u16>().is_ok_and(|start| {
                        b.parse::<u16>()
                            .is_ok_and(|end| start <= *port && *port <= end)
                    })
                })
        });
        if blocked {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "lockout_guard",
                "防误锁校验已拦截：禁止对 SSH 或面板端口添加不限来源的拒绝规则",
            ));
        }
    }
    Ok(())
}

struct Bins {
    ufw: PathBuf,
    firewalld: PathBuf,
    iptables: PathBuf,
    journalctl: PathBuf,
    auth_log: PathBuf,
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
            iptables: bin("ZAOOK_IPTABLES_BIN", "iptables"),
            journalctl: bin("ZAOOK_JOURNALCTL_BIN", "journalctl"),
            auth_log: bin("ZAOOK_AUTH_LOG", "/var/log/auth.log"),
        }
    }
}

const CMD_TIMEOUT: Duration = Duration::from_secs(10);

async fn command(bin: &Path, args: &[&str], limit: Duration) -> Result<String, AppError> {
    let mut cmd = Command::new(bin);
    cmd.args(args).env("LC_ALL", "C").stdin(Stdio::null());
    let mut cmd = tokio::process::Command::from(cmd);
    let output = tokio::time::timeout(limit, cmd.kill_on_drop(true).output())
        .await
        .map_err(|_| {
            AppError::api(
                StatusCode::GATEWAY_TIMEOUT,
                "security_command_timeout",
                "防火墙命令执行超时",
            )
        })?
        .map_err(|_| {
            AppError::api(
                StatusCode::SERVICE_UNAVAILABLE,
                "firewall_unavailable",
                "无法执行防火墙命令，请检查安装与权限",
            )
        })?;
    if !output.status.success() {
        return Err(AppError::api(
            StatusCode::BAD_GATEWAY,
            "firewall_command_failed",
            "防火墙命令执行失败，请检查服务状态与权限",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// IP 封禁
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct IpBan {
    pub id: i64,
    pub ip: String,
    pub reason: String,
    pub source: String,
    pub failed_count: i64,
    pub status: String,
    pub plan: String,
    pub rule_ref: String,
    pub expires_at: Option<i64>,
    pub created_at: i64,
}

impl IpBan {
    fn effective_status(&self, now: i64) -> &str {
        if self.status == "pending" {
            "pending"
        } else if self.expires_at.is_some_and(|at| at <= now) {
            "expired"
        } else {
            "active"
        }
    }
}

const BAN_COLUMNS: &str =
    "id, ip, reason, source, failed_count, status, plan, rule_ref, expires_at, created_at";

fn ban_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IpBan> {
    Ok(IpBan {
        id: row.get(0)?,
        ip: row.get(1)?,
        reason: row.get(2)?,
        source: row.get(3)?,
        failed_count: row.get(4)?,
        status: row.get(5)?,
        plan: row.get(6)?,
        rule_ref: row.get(7)?,
        expires_at: row.get(8)?,
        created_at: row.get(9)?,
    })
}

async fn list_ban_rows(db: &Db) -> Result<Vec<IpBan>, AppError> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {BAN_COLUMNS} FROM ip_bans ORDER BY id DESC LIMIT 200"
        ))?;
        stmt.query_map([], ban_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })
    .await
}

#[derive(Clone)]
struct BanDraft {
    ip: String,
    reason: String,
    source: &'static str,
    failed_count: i64,
    expires_at: Option<i64>,
    plan: String,
    confirm: bool,
}

fn ban_plan(backend: &Backend, ip: &IpAddr) -> String {
    match backend {
        Backend::Ufw => format!("ufw deny from {ip} comment \"zaook-ban:{{id}}\""),
        Backend::Firewalld => {
            let family = if ip.is_ipv4() { "ipv4" } else { "ipv6" };
            format!(
                "firewall-cmd --permanent --add-rich-rule=rule family=\"{family}\" source address=\"{ip}\" drop && firewall-cmd --reload"
            )
        }
        Backend::Nftables | Backend::None => format!("iptables -A INPUT -s {ip} -j DROP"),
    }
}

async fn upsert_ban(db: &Db, draft: &BanDraft, now: i64) -> Result<(IpBan, bool), AppError> {
    let draft = draft.clone();
    db.with_conn(move |c| -> Result<(IpBan, bool), AppError> {
        let existing = c
            .query_row(
                &format!("SELECT {BAN_COLUMNS} FROM ip_bans WHERE ip = ?1"),
                params![draft.ip],
                ban_from_row,
            )
            .optional()?;
        if let Some(mut ban) = existing {
            c.execute(
                "UPDATE ip_bans SET failed_count = failed_count + ?1, reason = ?2 WHERE id = ?3",
                params![draft.failed_count.max(0), draft.reason, ban.id],
            )?;
            ban.failed_count = ban.failed_count.saturating_add(draft.failed_count.max(0));
            ban.reason = draft.reason;
            return Ok((ban, false));
        }
        c.execute(
            "INSERT INTO ip_bans (ip, reason, source, failed_count, status, plan, rule_ref, expires_at, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?, '', ?, ?)",
            params![
                draft.ip,
                draft.reason,
                draft.source,
                draft.failed_count.max(1),
                draft.plan,
                draft.expires_at,
                now
            ],
        )?;
        let id = c.last_insert_rowid();
        let plan = ban_plan_for(&draft.plan, id);
        c.execute(
            "UPDATE ip_bans SET plan = ?1 WHERE id = ?2",
            params![plan, id],
        )?;
        let ban = c.query_row(
            &format!("SELECT {BAN_COLUMNS} FROM ip_bans WHERE id = ?1"),
            params![id],
            ban_from_row,
        )?;
        Ok((ban, true))
    })
    .await
}

fn ban_plan_for(plan: &str, id: i64) -> String {
    if plan.contains("zaook-ban:") || plan.contains("{id}") {
        plan.replace("{id}", &id.to_string())
    } else {
        plan.to_string()
    }
}

async fn mark_ban_applied(db: &Db, id: i64, status: &str, rule_ref: &str) -> Result<(), AppError> {
    let status = status.to_string();
    let rule_ref = rule_ref.to_string();
    db.with_conn(move |c| {
        c.execute(
            "UPDATE ip_bans SET status = ?1, rule_ref = ?2 WHERE id = ?3",
            params![status, rule_ref, id],
        )?;
        Ok(())
    })
    .await
}

async fn delete_ban_row(db: &Db, id: i64) -> Result<Option<IpBan>, AppError> {
    db.with_conn(move |c| -> Result<Option<IpBan>, AppError> {
        let existing = c
            .query_row(
                &format!("SELECT {BAN_COLUMNS} FROM ip_bans WHERE id = ?1"),
                params![id],
                ban_from_row,
            )
            .optional()?;
        if existing.is_some() {
            c.execute("DELETE FROM ip_bans WHERE id = ?1", params![id])?;
        }
        Ok(existing)
    })
    .await
}

async fn apply_ban(
    bins: &Bins,
    backend: &Backend,
    ip: &IpAddr,
    id: i64,
) -> Result<String, AppError> {
    match backend {
        Backend::Ufw => {
            let comment = format!("zaook-ban:{id}");
            command(
                &bins.ufw,
                &["deny", "from", &ip.to_string(), "comment", &comment],
                CMD_TIMEOUT,
            )
            .await?;
            let numbered = command(&bins.ufw, &["status", "numbered"], CMD_TIMEOUT)
                .await
                .unwrap_or_default();
            let rule_id = numbered.lines().find_map(|line| {
                line.contains(&comment)
                    .then(|| line.trim().trim_start_matches('[').split(']').next())
                    .flatten()
                    .map(str::trim)
                    .map(str::to_owned)
            });
            Ok(rule_id
                .map(|n| format!("ufw:{n}"))
                .unwrap_or_else(|| format!("ufw:comment:{comment}")))
        }
        Backend::Firewalld => {
            let family = if ip.is_ipv4() { "ipv4" } else { "ipv6" };
            let rule = format!("rule family=\"{family}\" source address=\"{ip}\" drop");
            command(
                &bins.firewalld,
                &["--permanent", &format!("--add-rich-rule={rule}")],
                CMD_TIMEOUT,
            )
            .await?;
            command(&bins.firewalld, &["--reload"], CMD_TIMEOUT).await?;
            Ok(format!("rich:{rule}"))
        }
        Backend::Nftables | Backend::None => Err(AppError::api(
            StatusCode::SERVICE_UNAVAILABLE,
            "firewall_unavailable",
            "IP 封禁需要 UFW 或 firewalld，已保留 dry-run 封禁计划，未写入系统规则",
        )),
    }
}

async fn remove_ban_rule(bins: &Bins, backend: &Backend, ban: &IpBan) -> Result<(), AppError> {
    match backend {
        Backend::Ufw if ban.status == "active" || !ban.rule_ref.is_empty() => {
            let numbered = command(&bins.ufw, &["status", "numbered"], CMD_TIMEOUT)
                .await
                .unwrap_or_default();
            let comment = format!("zaook-ban:{}", ban.id);
            let number = numbered
                .lines()
                .find(|line| line.contains(&comment))
                .and_then(|line| line.trim().trim_start_matches('[').split(']').next())
                .map(str::trim)
                .map(str::to_owned)
                .or_else(|| {
                    ban.rule_ref
                        .strip_prefix("ufw:")
                        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                        .map(str::to_owned)
                });
            if let Some(number) = number {
                command(&bins.ufw, &["--force", "delete", &number], CMD_TIMEOUT).await?;
            }
        }
        Backend::Firewalld if ban.status == "active" || !ban.rule_ref.is_empty() => {
            if let Some(rule) = ban.rule_ref.strip_prefix("rich:") {
                command(
                    &bins.firewalld,
                    &["--permanent", &format!("--remove-rich-rule={rule}")],
                    CMD_TIMEOUT,
                )
                .await?;
                command(&bins.firewalld, &["--reload"], CMD_TIMEOUT).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BanInput {
    ip: String,
    #[serde(default)]
    reason: String,
    #[serde(default = "default_ban_source")]
    source: String,
    #[serde(default)]
    failed_count: i64,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    confirm: bool,
}

fn default_ban_source() -> String {
    "manual".into()
}

impl BanInput {
    fn validate(self, now: i64) -> Result<BanDraft, AppError> {
        let ip_text = self.ip.trim();
        let Ok(ip) = ip_text.parse::<IpAddr>() else {
            return Err(invalid(
                "invalid_ban_ip",
                "请输入单个有效的 IPv4 或 IPv6 地址，不支持 CIDR 网段",
            ));
        };
        if protected_reason(ip, &ssh_client_ips()).is_some() {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "lockout_guard",
                GUARD_MESSAGE,
            ));
        }
        let source: &'static str = match self.source.as_str() {
            "login" => "login",
            "ssh" => "ssh",
            "firewall" => "firewall",
            "manual" => "manual",
            _ => return Err(invalid("invalid_ban_source", "封禁来源无效")),
        };
        let reason = sanitize_text(self.reason.trim());
        if reason.chars().count() > 128 {
            return Err(invalid("invalid_ban_reason", "封禁原因最多 128 个字符"));
        }
        if !(0..=100_000).contains(&self.failed_count) {
            return Err(invalid("invalid_failed_count", "失败次数超出允许范围"));
        }
        if let Some(at) = self.expires_at
            && (at <= now || at > now + 365 * 86_400)
        {
            return Err(invalid(
                "invalid_expires_at",
                "过期时间需大于当前时间且不超过 365 天",
            ));
        }
        Ok(BanDraft {
            ip: ip.to_string(),
            reason,
            source,
            failed_count: self.failed_count,
            expires_at: self.expires_at,
            plan: String::new(),
            confirm: self.confirm,
        })
    }
}

fn ban_reply(ban: &IpBan, now: i64, dry_run: bool) -> Value {
    json!({
        "ban": ban,
        "status": ban.effective_status(now),
        "dry_run": dry_run,
        "applied": ban.status == "active",
        "plan": ban.plan,
    })
}

/// 登录失败达到限流阈值后生成待确认封禁计划，不自动写系统防火墙。
pub(crate) async fn auto_ban_login_failure(state: &AppState, ip: &str, failures: u32) {
    let Ok(addr) = ip.trim().parse::<IpAddr>() else {
        return;
    };
    if protected_reason(addr, &ssh_client_ips()).is_some() {
        return;
    }
    let now = now_unix();
    let backend = status_snapshot().await.backend;
    let draft = BanDraft {
        ip: addr.to_string(),
        reason: format!("面板登录连续失败 {failures} 次，达到自动封禁阈值（待确认）"),
        source: "login",
        failed_count: i64::from(failures),
        expires_at: Some(now + 86_400),
        plan: ban_plan(&backend, &addr),
        confirm: false,
    };
    match upsert_ban(&state.db, &draft, now).await {
        Ok((ban, created)) if created => {
            let _ = write_audit(
                &state.db,
                "system",
                ip,
                "firewall.ban.auto_plan",
                &addr.to_string(),
                "success",
                &json!({"source":"login","dry_run":true,"plan":ban.plan}),
                0,
            )
            .await;
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(code = err.code(), "auto ban plan failed"),
    }
}

async fn list_bans(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let now = now_unix();
    let bans = list_ban_rows(&access.state.db).await?;
    let items: Vec<Value> = bans
        .iter()
        .map(|ban| {
            let mut value = serde_json::to_value(ban).unwrap_or(json!({}));
            value["effective_status"] = json!(ban.effective_status(now));
            value
        })
        .collect();
    Ok(Json(ApiResponse {
        data: json!({"items": items, "now": now}),
    }))
}

async fn apply_pending_ban(state: &AppState, ban: &IpBan) -> Result<IpBan, AppError> {
    let Ok(ip) = ban.ip.parse::<IpAddr>() else {
        return Err(invalid("invalid_ban_ip", "封禁地址无效"));
    };
    if protected_reason(ip, &ssh_client_ips()).is_some() {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "lockout_guard",
            GUARD_MESSAGE,
        ));
    }
    let now = now_unix();
    if ban.effective_status(now) == "active" {
        return Ok(ban.clone());
    }
    let status = status_snapshot().await;
    let bins = Bins::from_env();
    if ban.status == "expired" {
        let _ = remove_ban_rule(&bins, &status.backend, ban).await;
    }
    let rule_ref = apply_ban(&bins, &status.backend, &ip, ban.id).await?;
    mark_ban_applied(&state.db, ban.id, "active", &rule_ref).await?;
    let mut updated = ban.clone();
    updated.status = "active".into();
    updated.rule_ref = rule_ref;
    Ok(updated)
}

async fn create_ban(
    access: FileAccess,
    payload: Result<Json<BanInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let now = now_unix();
    let input = json_body(payload)?.validate(now)?;
    let backend = status_snapshot().await.backend;
    let Ok(ip) = input.ip.parse::<IpAddr>() else {
        return Err(invalid("invalid_ban_ip", "封禁地址无效"));
    };
    let mut draft = input.clone();
    draft.plan = ban_plan(&backend, &ip);
    let (ban, created) = upsert_ban(&state.db, &draft, now).await?;
    let (result, dry_run) = if input.confirm {
        match apply_pending_ban(&state, &ban).await {
            Ok(updated) => (Ok(ban_reply(&updated, now, false)), false),
            Err(err) => {
                // 未成功写入系统规则时保持 pending 计划，绝不伪装成已封禁。
                let _ = find_ban_by_id(&state.db, ban.id).await?;
                (Err(err), true)
            }
        }
    } else {
        (Ok(ban_reply(&ban, now, true)), true)
    };
    let detail = json!({
        "ip": draft.ip,
        "source": draft.source,
        "reason": draft.reason,
        "confirm": draft.confirm,
        "dry_run": dry_run,
        "created": created,
    });
    let data = access
        .audited("firewall.ban.add", &draft.ip, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn confirm_ban(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let now = now_unix();
    let Some(ban) = find_ban_by_id(&state.db, id).await? else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "封禁计划不存在",
        ));
    };
    let result = apply_pending_ban(&state, &ban)
        .await
        .map(|updated| ban_reply(&updated, now, false));
    let detail = json!({"ip": ban.ip, "plan": ban.plan});
    let data = access
        .audited("firewall.ban.confirm", &ban.ip, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn find_ban_by_id(db: &Db, id: i64) -> Result<Option<IpBan>, AppError> {
    db.with_conn(move |c| {
        c.query_row(
            &format!("SELECT {BAN_COLUMNS} FROM ip_bans WHERE id = ?1"),
            params![id],
            ban_from_row,
        )
        .optional()
        .map_err(Into::into)
    })
    .await
}

async fn delete_ban(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let Some(ban) = delete_ban_row(&state.db, id).await? else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "封禁记录不存在",
        ));
    };
    let backend = status_snapshot().await.backend;
    let result = remove_ban_rule(&Bins::from_env(), &backend, &ban)
        .await
        .map(|()| json!({"unbanned": ban.ip, "id": id}));
    let data = access
        .audited(
            "firewall.ban.delete",
            &ban.ip,
            json!({"source": ban.source}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// SSH 登录失败统计
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SshFailures {
    pub source: String,
    pub available: bool,
    pub total_failed: i64,
    pub total_success: i64,
    pub unique_ips: usize,
    pub top_ips: Vec<SshIpStat>,
    pub recent: Vec<SshEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SshIpStat {
    pub ip: String,
    pub failed: i64,
    pub success: i64,
    pub last_seen: String,
    #[serde(default)]
    pub banned: bool,
    #[serde(default)]
    pub pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SshEvent {
    pub ip: String,
    pub kind: String,
    pub user: String,
    pub time: String,
}

fn line_time(line: &str) -> String {
    let first = line.trim_start();
    if first.len() >= 15 && first.as_bytes()[3] == b' ' {
        first.chars().take(15).collect()
    } else {
        first.chars().take(19).collect()
    }
}

fn after_from(line: &str) -> Option<IpAddr> {
    let mut rest = line;
    while let Some(pos) = rest.find("from ") {
        let tail = &rest[pos + 5..];
        let token = tail.split_whitespace().next()?;
        if let Ok(ip) = token.parse::<IpAddr>() {
            return Some(ip);
        }
        rest = tail;
    }
    None
}

fn failure_user(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let marker = if lower.contains("for invalid user ") {
        "for invalid user "
    } else if lower.contains("for ") {
        "for "
    } else {
        return String::new();
    };
    lower
        .split_once(marker)
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or("")
        .chars()
        .take(64)
        .collect()
}

pub(crate) fn parse_ssh_log(text: &str) -> SshFailures {
    #[derive(Default)]
    struct Acc {
        failed: i64,
        success: i64,
        last_seen: String,
    }
    let mut stats: BTreeMap<IpAddr, Acc> = BTreeMap::new();
    let mut recent: Vec<SshEvent> = Vec::new();
    let mut total_failed = 0;
    let mut total_success = 0;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let failed = [
            "failed password",
            "failed publickey",
            "failed keyboard-interactive",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        let success = lower.contains("accepted password")
            || lower.contains("accepted publickey")
            || lower.contains("accepted keyboard-interactive");
        if !failed && !success {
            continue;
        }
        let Some(ip) = after_from(line) else { continue };
        let time = line_time(line);
        let entry = stats.entry(ip).or_default();
        entry.last_seen = time.clone();
        if failed {
            entry.failed += 1;
            total_failed += 1;
            if recent.len() < 60 {
                recent.push(SshEvent {
                    ip: ip.to_string(),
                    kind: "failed".into(),
                    user: failure_user(line),
                    time,
                });
            }
        } else {
            entry.success += 1;
            total_success += 1;
            if recent.len() < 60 {
                recent.push(SshEvent {
                    ip: ip.to_string(),
                    kind: "success".into(),
                    user: failure_user(line),
                    time,
                });
            }
        }
    }
    let unique_ips = stats.len();
    let mut top_ips: Vec<SshIpStat> = stats
        .into_iter()
        .map(|(ip, acc)| SshIpStat {
            ip: ip.to_string(),
            failed: acc.failed,
            success: acc.success,
            last_seen: acc.last_seen,
            banned: false,
            pending: false,
        })
        .collect();
    top_ips.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| a.ip.cmp(&b.ip)));
    top_ips.truncate(30);
    recent.reverse();
    SshFailures {
        source: String::new(),
        available: false,
        total_failed,
        total_success,
        unique_ips,
        top_ips,
        recent,
    }
}

fn read_ssh_auth_sources() -> (String, String, bool) {
    let bins = Bins::from_env();
    let mut combined = String::new();
    let mut sources = Vec::new();
    if let Ok(text) = fs::read_to_string(&bins.auth_log) {
        combined.push_str(&text);
        combined.push('\n');
        sources.push(bins.auth_log.to_string_lossy().into_owned());
    }
    if let Ok(output) = Command::new(&bins.journalctl)
        .args(["-u", "ssh", "-u", "sshd", "--no-pager", "-n", "2000"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        combined.push_str(&String::from_utf8_lossy(&output.stdout));
        sources.push("journalctl".into());
    }
    (combined, sources.join(" + "), !sources.is_empty())
}

async fn ssh_login_failures(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let (text, source, available) = tokio::task::spawn_blocking(read_ssh_auth_sources)
        .await
        .unwrap_or_else(|_| (String::new(), String::new(), false));
    let mut stats = parse_ssh_log(&text);
    stats.source = source;
    stats.available = available;
    let bans = list_ban_rows(&access.state.db).await?;
    let now = now_unix();
    for item in &mut stats.top_ips {
        item.banned = bans
            .iter()
            .any(|b| b.ip == item.ip && b.effective_status(now) == "active");
        item.pending = bans
            .iter()
            .any(|b| b.ip == item.ip && b.status == "pending");
    }
    Ok(Json(ApiResponse { data: json!(stats) }))
}

// ---------------------------------------------------------------------------
// 端口转发
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Forward {
    pub id: i64,
    pub listen_port: i64,
    pub target_host: String,
    pub target_port: i64,
    pub protocol: String,
    pub enabled: bool,
    pub plan: String,
    pub applied: bool,
    pub created_at: i64,
}

const FORWARD_COLUMNS: &str =
    "id, listen_port, target_host, target_port, protocol, enabled, plan, applied, created_at";

fn forward_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Forward> {
    Ok(Forward {
        id: row.get(0)?,
        listen_port: row.get(1)?,
        target_host: row.get(2)?,
        target_port: row.get(3)?,
        protocol: row.get(4)?,
        enabled: row.get::<_, i64>(5)? != 0,
        plan: row.get(6)?,
        applied: row.get::<_, i64>(7)? != 0,
        created_at: row.get(8)?,
    })
}

fn forward_bounds() -> (u16, u16) {
    let parse = |key: &str, default: u16| {
        env::var(key)
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(default)
    };
    let min = parse("ZAOOK_FORWARD_MIN_PORT", 1024);
    let max = parse("ZAOOK_FORWARD_MAX_PORT", 65535);
    if min <= max { (min, max) } else { (max, min) }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForwardInput {
    listen_port: u16,
    target_host: String,
    target_port: u16,
    protocol: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

impl ForwardInput {
    fn validate(&self) -> Result<(IpAddr, u16), AppError> {
        let (min, max) = forward_bounds();
        if !(min..=max).contains(&self.listen_port) {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "forward_port_out_of_range",
                format!("监听端口需在受控范围 {min}–{max} 内"),
            ));
        }
        if self.target_port == 0 {
            return Err(invalid("invalid_target_port", "目标端口必须为 1–65535"));
        }
        if !matches!(self.protocol.as_str(), "tcp" | "udp") {
            return Err(invalid("invalid_protocol", "协议只能是 tcp 或 udp"));
        }
        let host = self.target_host.trim();
        let Ok(ip) = host.parse::<IpAddr>() else {
            return Err(invalid(
                "invalid_target_host",
                "目标主机必须是有效的 IP 地址",
            ));
        };
        Ok((ip, self.target_port))
    }

    fn plan(&self, backend: &Backend) -> String {
        let host = self.target_host.trim();
        let proto = self.protocol.as_str();
        match backend {
            Backend::Firewalld => format!(
                "firewall-cmd --permanent --add-forward-port=port={}:proto={proto}:toport={}:toaddr={host} && firewall-cmd --reload",
                self.listen_port, self.target_port
            ),
            _ => format!(
                "iptables -t nat -A PREROUTING -p {proto} --dport {} -j DNAT --to-destination {host}:{}",
                self.listen_port, self.target_port
            ),
        }
    }
}

fn port_in_spec(spec: &str, port: u16) -> bool {
    spec.parse::<u16>().is_ok_and(|n| n == port)
        || spec.split_once([':', '-']).is_some_and(|(a, b)| {
            a.parse::<u16>().is_ok_and(|start| {
                b.parse::<u16>()
                    .is_ok_and(|end| start <= port && port <= end)
            })
        })
}

async fn apply_forward(
    bins: &Bins,
    backend: &Backend,
    input: &ForwardInput,
    remove: bool,
) -> Result<bool, AppError> {
    let host = input.target_host.trim();
    let proto = input.protocol.as_str();
    match backend {
        Backend::Firewalld => {
            let flag = if remove {
                "--remove-forward-port"
            } else {
                "--add-forward-port"
            };
            let value = format!(
                "port={}:proto={proto}:toport={}:toaddr={host}",
                input.listen_port, input.target_port
            );
            command(
                &bins.firewalld,
                &["--permanent", &format!("{flag}={value}")],
                CMD_TIMEOUT,
            )
            .await?;
            command(&bins.firewalld, &["--reload"], CMD_TIMEOUT).await?;
            Ok(true)
        }
        _ => {
            let op = if remove { "-D" } else { "-A" };
            let pre = format!(
                "-p {proto} --dport {} -j DNAT --to-destination {host}:{}",
                input.listen_port, input.target_port
            );
            let mut args = vec!["-t", "nat", op];
            args.extend(pre.split_whitespace());
            if command(&bins.iptables, &args, CMD_TIMEOUT).await.is_err() {
                return Ok(false);
            }
            let allow = format!(
                "-p {proto} -d {host} --dport {} -j ACCEPT",
                input.target_port
            );
            let mut fwd_args = vec!["-A", "FORWARD"];
            fwd_args.extend(allow.split_whitespace());
            let _ = command(&bins.iptables, &fwd_args, CMD_TIMEOUT).await;
            let masq = format!(
                "-p {proto} -d {host} --dport {} -j MASQUERADE",
                input.target_port
            );
            let mut post_args = vec!["-t", "nat", "-A", "POSTROUTING"];
            post_args.extend(masq.split_whitespace());
            let _ = command(&bins.iptables, &post_args, CMD_TIMEOUT).await;
            Ok(true)
        }
    }
}

async fn check_forward_conflicts(state: &AppState, input: &ForwardInput) -> Result<(), AppError> {
    let port = input.listen_port;
    let protocol = input.protocol.as_str().to_string();
    let query_protocol = protocol.clone();
    let db = state.db.clone();
    db.with_conn(move |c| -> Result<(), AppError> {
        let count: i64 = c.query_row(
            "SELECT COUNT(*) FROM firewall_forwards WHERE listen_port = ?1 AND (protocol = ?2 OR enabled = 1)",
            params![i64::from(port), query_protocol],
            |r| r.get(0),
        )?;
        if count > 0 {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "forward_conflict",
                "该监听端口已存在转发规则或同端口启用了其他协议转发",
            ));
        }
        Ok(())
    })
    .await?;
    let ssh_port = crate::ssh::current_settings().map(|s| s.port).unwrap_or(22);
    let panel_port = state.config.server.port;
    if [ssh_port, panel_port].contains(&port) {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "protected_port",
            "禁止转发 SSH 或面板自身监听端口，以免误锁管理服务",
        ));
    }
    let current = status_snapshot().await;
    if current.rules.iter().any(|rule| {
        rule.action == "allow"
            && port_in_spec(&rule.port, port)
            && (rule.protocol.is_empty() || rule.protocol == protocol)
    }) {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "forward_conflict",
            "该端口已被现有防火墙放行规则占用，请先调整规则",
        ));
    }
    Ok(())
}

async fn list_forwards(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let (min, max) = forward_bounds();
    let forwards = access
        .state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {FORWARD_COLUMNS} FROM firewall_forwards ORDER BY id DESC LIMIT 200"
            ))?;
            stmt.query_map([], forward_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"items": forwards, "min_port": min, "max_port": max}),
    }))
}

async fn create_forward(
    access: FileAccess,
    payload: Result<Json<ForwardInput>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let input = json_body(payload)?;
    input.validate()?;
    check_forward_conflicts(&state, &input).await?;
    let backend = status_snapshot().await.backend;
    let plan = input.plan(&backend);
    let now = now_unix();
    let stored = input.clone();
    let applied = apply_forward(&Bins::from_env(), &backend, &input, false)
        .await
        .unwrap_or(false);
    let row = state
        .db
        .with_conn(move |c| -> Result<Forward, AppError> {
            c.execute(
                "INSERT INTO firewall_forwards (listen_port, target_host, target_port, protocol, enabled, plan, applied, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    i64::from(stored.listen_port),
                    stored.target_host.trim(),
                    i64::from(stored.target_port),
                    stored.protocol,
                    i64::from(stored.enabled),
                    plan,
                    i64::from(applied),
                    now
                ],
            )?;
            let id = c.last_insert_rowid();
            c.query_row(
                &format!("SELECT {FORWARD_COLUMNS} FROM firewall_forwards WHERE id = ?1"),
                params![id],
                forward_from_row,
            )
            .map_err(Into::into)
        })
        .await?;
    let detail = json!({
        "listen_port": row.listen_port,
        "target_host": row.target_host,
        "target_port": row.target_port,
        "protocol": row.protocol,
        "applied": row.applied,
        "plan": row.plan,
    });
    let data = access
        .audited(
            "firewall.forward.add",
            &format!(
                "{}:{} -> {}:{}",
                row.protocol, row.listen_port, row.target_host, row.target_port
            ),
            detail,
            started,
            Ok(json!(row)),
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_forward(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let existing = state
        .db
        .with_conn(move |c| {
            c.query_row(
                &format!("SELECT {FORWARD_COLUMNS} FROM firewall_forwards WHERE id = ?1"),
                params![id],
                forward_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
        .await?;
    let Some(row) = existing else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "端口转发规则不存在",
        ));
    };
    let backend = status_snapshot().await.backend;
    let input = ForwardInput {
        listen_port: row.listen_port as u16,
        target_host: row.target_host.clone(),
        target_port: row.target_port as u16,
        protocol: row.protocol.clone(),
        enabled: row.enabled,
    };
    let removed = if row.applied {
        apply_forward(&Bins::from_env(), &backend, &input, true)
            .await
            .unwrap_or(false)
    } else {
        false
    };
    let db = state.db.clone();
    db.with_conn(move |c| {
        c.execute("DELETE FROM firewall_forwards WHERE id = ?1", params![id])?;
        Ok(())
    })
    .await?;
    let data = access
        .audited(
            "firewall.forward.delete",
            &format!("{}:{}", row.protocol, row.listen_port),
            json!({"rule_removed": removed, "plan": row.plan}),
            started,
            Ok(json!({"deleted": id, "rule_removed": removed})),
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// 安全体检
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct ScanItem {
    pub id: String,
    pub title: String,
    pub severity: String,
    pub status: String,
    pub detail: String,
    pub advice: String,
    pub suggestion: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct ScanReport {
    pub id: i64,
    pub started_at: i64,
    pub finished_at: i64,
    pub score: i64,
    pub status: String,
    pub items: Vec<ScanItem>,
}

const WEAK_PASSWORDS: [&str; 7] = [
    "12345678",
    "123456789",
    "password",
    "admin123",
    "zaook123",
    "qwertyui",
    "root1234",
];

fn item(
    id: &str,
    title: &str,
    severity: &str,
    status: &str,
    detail: impl Into<String>,
    advice: impl Into<String>,
    suggestion: Option<Value>,
) -> ScanItem {
    ScanItem {
        id: id.into(),
        title: title.into(),
        severity: severity.into(),
        status: status.into(),
        detail: detail.into(),
        advice: advice.into(),
        suggestion,
    }
}

pub(crate) fn scan_score(items: &[ScanItem]) -> i64 {
    let penalty = |severity: &str| match severity {
        "critical" => 30,
        "high" => 20,
        "medium" => 8,
        "low" => 3,
        _ => 0,
    };
    let loss: i64 = items
        .iter()
        .filter(|i| i.status != "pass")
        .map(|i| penalty(&i.severity))
        .sum();
    (100 - loss).clamp(0, 100)
}

async fn build_scan_report(state: &AppState) -> Result<Vec<ScanItem>, AppError> {
    let mut items = Vec::new();
    let now = now_unix();
    let ssh = crate::ssh::current_settings().unwrap_or_default();
    let fw = status_snapshot().await;

    if ssh.permit_root_login == "yes" {
        items.push(item(
            "ssh_root_login",
            "SSH 允许 root 密码登录",
            "high",
            "fail",
            "PermitRootLogin=yes，root 账号可直接通过密码远程登录。",
            "建议改为 prohibit-password 或 no，使用普通账号登录后提权。",
            Some(json!({"page":"ssh","field":"permit_root_login","value":"no"})),
        ));
    } else {
        items.push(item(
            "ssh_root_login",
            "SSH root 登录已受限",
            "info",
            "pass",
            format!("PermitRootLogin={}", ssh.permit_root_login),
            "保持当前配置即可。",
            None,
        ));
    }

    if ssh.password_authentication == "yes" {
        items.push(item(
            "ssh_password_auth",
            "SSH 启用密码认证",
            "medium",
            "warning",
            "PasswordAuthentication=yes，易受弱口令与暴力破解影响。",
            "建议部署公钥后改为 no，仅保留 PubkeyAuthentication=yes。",
            Some(json!({"page":"ssh","field":"password_authentication","value":"no"})),
        ));
    } else {
        items.push(item(
            "ssh_password_auth",
            "SSH 仅使用非密码认证",
            "info",
            "pass",
            "PasswordAuthentication=no。",
            "保持当前配置即可。",
            None,
        ));
    }

    let users = state.db.list_users().await?;
    let weak = tokio::task::spawn_blocking(move || -> Vec<String> {
        users
            .iter()
            .filter(|u| {
                WEAK_PASSWORDS
                    .iter()
                    .any(|candidate| verify_password(candidate, &u.password_hash))
            })
            .map(|u| u.username.clone())
            .collect()
    })
    .await
    .unwrap_or_default();
    if ssh.permit_empty_passwords == "yes" || !weak.is_empty() {
        let mut detail = Vec::new();
        if !weak.is_empty() {
            detail.push(format!("弱口令账号：{}", weak.join("、")));
        }
        if ssh.permit_empty_passwords == "yes" {
            detail.push("PermitEmptyPasswords=yes".into());
        }
        items.push(item(
            "weak_passwords",
            "存在弱口令或允许空密码",
            "critical",
            "fail",
            detail.join("；"),
            "立即为上述账号设置高强度密码，并将 PermitEmptyPasswords 设为 no。",
            Some(json!({"page":"ssh","field":"permit_empty_passwords","value":"no"})),
        ));
    } else {
        items.push(item(
            "weak_passwords",
            "未发现常见弱口令与空密码",
            "info",
            "pass",
            "已核验面板账号密码复杂度及 SSH 空密码开关。",
            "保持当前配置即可。",
            None,
        ));
    }

    if fw.backend == Backend::Nftables {
        items.push(item(
            "firewall_status",
            "仅检测到 nftables",
            "medium",
            "warning",
            "面板专属入站规则不代表全局防火墙策略已启用。",
            "请核查主机入站默认策略和 SSH、面板端口的放行范围。",
            Some(json!({"page":"firewall"})),
        ));
    } else if !fw.available || !fw.active {
        items.push(item(
            "firewall_status",
            "系统防火墙未启用或不可用",
            "high",
            "fail",
            if fw.available {
                format!("{} 当前未启用", fw.backend.as_str())
            } else {
                "未检测到 UFW 或 firewalld".into()
            },
            "启用 UFW 或 firewalld，并先放行 SSH 与面板端口，避免误锁。",
            Some(json!({"page":"firewall"})),
        ));
    } else {
        items.push(item(
            "firewall_status",
            "系统防火墙已启用",
            "info",
            "pass",
            format!(
                "{} · 默认入站策略 {}",
                fw.backend.as_str(),
                fw.default_incoming.as_deref().unwrap_or("未声明")
            ),
            "保持当前配置即可。",
            None,
        ));
    }

    let exposed: Vec<String> = fw
        .rules
        .iter()
        .filter(|r| {
            r.action == "allow"
                && matches!(
                    r.source.as_str(),
                    "Anywhere" | "Anywhere (v6)" | "*" | "0.0.0.0/0" | "::/0" | ""
                )
                && (port_in_spec(&r.port, state.config.server.port)
                    || port_in_spec(&r.port, ssh.port))
        })
        .map(|r| format!("{}/{}", r.port, r.protocol))
        .collect();
    let wildcard_bind = state.config.server.host == "0.0.0.0" || state.config.server.host == "::";
    if !fw.active
        || fw.default_incoming.as_deref() == Some("allow")
        || !exposed.is_empty()
        || wildcard_bind
    {
        let mut reasons = Vec::new();
        if wildcard_bind {
            reasons.push(format!("面板监听 {}", state.config.server.host));
        }
        if fw.default_incoming.as_deref() == Some("allow") {
            reasons.push("防火墙默认允许所有入站".into());
        }
        if !exposed.is_empty() {
            reasons.push(format!("端口 {} 对任意来源放行", exposed.join("、")));
        }
        if !fw.active {
            reasons.push("防火墙未启用".into());
        }
        items.push(item(
            "panel_exposure",
            "面板或 SSH 端口暴露面过大",
            "high",
            "fail",
            reasons.join("；"),
            format!(
                "将面板端口 {} 与 SSH 端口 {} 限制为可信来源访问，或绑定内网地址。",
                state.config.server.port, ssh.port
            ),
            Some(json!({"page":"firewall"})),
        ));
    } else {
        items.push(item(
            "panel_exposure",
            "面板端口暴露受控",
            "info",
            "pass",
            format!(
                "面板端口 {}，SSH 端口 {}",
                state.config.server.port, ssh.port
            ),
            "保持当前配置即可。",
            None,
        ));
    }

    let all_users = state.db.list_users().await?;
    let no_totp: Vec<String> = all_users
        .iter()
        .filter(|u| !u.totp_enabled)
        .map(|u| u.username.clone())
        .collect();
    if !no_totp.is_empty() {
        items.push(item(
            "totp",
            "部分账号未启用 TOTP",
            "medium",
            "warning",
            format!("未启用双因素认证：{}", no_totp.join("、")),
            "在「账号与安全」中为管理员账号开启 TOTP 动态口令。",
            Some(json!({"page":"settings"})),
        ));
    } else {
        items.push(item(
            "totp",
            "全部账号已启用 TOTP",
            "info",
            "pass",
            "所有面板账号均启用了双因素认证。",
            "保持当前配置即可。",
            None,
        ));
    }

    let expiring = state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT name, valid_to FROM ssl_certificates")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await
        .unwrap_or_default();
    let expired: Vec<String> = expiring
        .iter()
        .filter(|(_, to)| *to <= now)
        .map(|(name, _)| name.clone())
        .collect();
    let soon: Vec<String> = expiring
        .iter()
        .filter(|(_, to)| *to > now && *to <= now + 30 * 86_400)
        .map(|(name, _)| name.clone())
        .collect();
    if !expired.is_empty() {
        items.push(item(
            "certificate_expiry",
            "存在已过期证书",
            "high",
            "fail",
            format!("已过期：{}", expired.join("、")),
            "前往证书管理页面续签或重新部署证书。",
            Some(json!({"page":"certificate"})),
        ));
    } else if !soon.is_empty() {
        items.push(item(
            "certificate_expiry",
            "存在 30 天内到期证书",
            "low",
            "warning",
            format!("即将到期：{}", soon.join("、")),
            "提前续签证书，避免站点 HTTPS 中断。",
            Some(json!({"page":"certificate"})),
        ));
    } else {
        items.push(item(
            "certificate_expiry",
            "证书有效期正常",
            "info",
            "pass",
            "未发现过期或 30 天内到期的证书。",
            "保持当前配置即可。",
            None,
        ));
    }

    let pending = list_ban_rows(&state.db)
        .await?
        .into_iter()
        .filter(|b| b.status == "pending")
        .count();
    if pending > 0 {
        items.push(item(
            "pending_ban_plans",
            "存在待确认封禁计划",
            "low",
            "warning",
            format!("{pending} 条登录/SSH 爆破封禁计划处于 dry-run 状态，尚未写入防火墙。"),
            "在防火墙「IP 封禁」页核对来源并确认应用，或删除误报计划。",
            Some(json!({"page":"firewall","tab":"bans"})),
        ));
    }

    Ok(items)
}

async fn run_scan(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let state = access.state.clone();
    let started_at = now_unix();
    let result = build_scan_report(&state).await;
    let report = match result {
        Ok(items) => {
            let score = scan_score(&items);
            let finished_at = now_unix();
            let payload = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
            let db = state.db.clone();
            let id = db
                .with_conn(move |c| -> Result<i64, AppError> {
                    c.execute(
                        "INSERT INTO security_scans (started_at, finished_at, score, items_json, status)
                         VALUES (?1, ?2, ?3, ?4, 'completed')",
                        params![started_at, finished_at, score, payload],
                    )?;
                    Ok(c.last_insert_rowid())
                })
                .await?;
            let sync =
                findings::sync_from_scan(&state.db, access.user_id, &items, finished_at).await?;
            let _ = write_audit(
                &state.db,
                &access.actor,
                &access.ip,
                "security.finding.sync",
                &format!("security_scan:{id}"),
                "success",
                &json!({
                    "scan_id": id,
                    "created": sync.created,
                    "updated": sync.updated,
                    "total": sync.total,
                }),
                started.elapsed().as_millis() as i64,
            )
            .await;
            Ok(ScanReport {
                id,
                started_at,
                finished_at,
                score,
                status: "completed".into(),
                items,
            })
        }
        Err(err) => {
            let db = state.db.clone();
            let finished_at = now_unix();
            let _ = db
                .with_conn(move |c| {
                    c.execute(
                        "INSERT INTO security_scans (started_at, finished_at, score, items_json, status)
                         VALUES (?1, ?2, 0, '[]', 'failed')",
                        params![started_at, finished_at],
                    )?;
                    Ok(())
                })
                .await;
            Err(err)
        }
    };
    let data = access
        .audited(
            "security.scan.run",
            "security_scan",
            json!({}),
            started,
            report,
        )
        .await?;
    Ok(Json(ApiResponse { data: json!(data) }))
}

fn scan_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScanReport> {
    let raw: String = row.get(4)?;
    let items: Vec<ScanItem> = serde_json::from_str(&raw).unwrap_or_default();
    Ok(ScanReport {
        id: row.get(0)?,
        started_at: row.get(1)?,
        finished_at: row.get(2)?,
        score: row.get(3)?,
        status: row.get(5)?,
        items,
    })
}

const SCAN_COLUMNS: &str = "id, started_at, finished_at, score, items_json, status";

async fn list_scans(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    let scans = access
        .state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {SCAN_COLUMNS} FROM security_scans ORDER BY id DESC LIMIT 20"
            ))?;
            stmt.query_map([], scan_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"items": scans}),
    }))
}

async fn get_scan(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let scan = access
        .state
        .db
        .with_conn(move |c| {
            c.query_row(
                &format!("SELECT {SCAN_COLUMNS} FROM security_scans WHERE id = ?1"),
                params![id],
                scan_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
        .await?;
    let Some(scan) = scan else {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "not_found",
            "体检报告不存在",
        ));
    };
    Ok(Json(ApiResponse { data: json!(scan) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_blocks_loopback_lan_ssh_client_and_wide_cidrs() {
        assert_eq!(
            protected_reason("127.0.0.1".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        assert_eq!(
            protected_reason("10.1.2.3".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        assert_eq!(
            protected_reason("172.20.1.1".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        assert_eq!(
            protected_reason("192.168.0.5".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        assert_eq!(
            protected_reason("::1".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        assert_eq!(
            protected_reason("fe80::1".parse().unwrap(), &[]),
            Some("local_or_loopback")
        );
        let client: IpAddr = "203.0.113.9".parse().unwrap();
        assert_eq!(protected_reason(client, &[client]), Some("ssh_client"));
        assert_eq!(protected_reason("198.51.100.7".parse().unwrap(), &[]), None);
        for source in [
            "127.0.0.1",
            "10.0.0.0/8",
            "192.168.1.0/24",
            "0.0.0.0/0",
            "::1",
            "fe80::/10",
        ] {
            assert_eq!(
                guard_source(source).unwrap_err().code(),
                "lockout_guard",
                "{source}"
            );
        }
        for source in ["198.51.100.7", "203.0.113.0/24", "2001:db8::/32"] {
            assert!(guard_source(source).is_ok(), "{source}");
        }
    }

    #[test]
    fn parse_ssh_auth_log_counts_failures_successes_and_ips() {
        let log = "\
Dec 29 10:00:01 host sshd[1]: Failed password for invalid user admin from 198.51.100.7 port 4444 ssh2
Dec 29 10:00:02 host sshd[1]: Invalid user admin from 198.51.100.7 port 4444
Dec 29 10:00:05 host sshd[2]: Failed publickey for root from 203.0.113.8 port 5555 ssh2
Dec 29 10:00:06 host sshd[3]: Accepted publickey for ops from 203.0.113.8 port 5555 ssh2
Dec 29 10:00:09 host sshd[4]: Failed password for root from 198.51.100.7 port 6000 ssh2
";
        let data = parse_ssh_log(log);
        assert_eq!(data.total_failed, 3);
        assert_eq!(data.total_success, 1);
        assert_eq!(data.unique_ips, 2);
        assert_eq!(data.top_ips[0].ip, "198.51.100.7");
        assert_eq!(data.top_ips[0].failed, 2);
        assert_eq!(data.top_ips[1].success, 1);
        assert_eq!(data.recent.len(), 4);
        assert_eq!(data.recent[0].kind, "failed");
    }

    #[test]
    fn ban_plan_and_forward_validation_are_constrained() {
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        assert_eq!(
            ban_plan_for(&ban_plan(&Backend::Ufw, &ip), 3),
            "ufw deny from 198.51.100.7 comment \"zaook-ban:3\""
        );
        assert!(
            ban_plan(&Backend::Firewalld, &ip)
                .contains("family=\"ipv4\" source address=\"198.51.100.7\" drop")
        );
        assert!(ban_plan(&Backend::None, &ip).starts_with("iptables -A INPUT"));
        let input = ForwardInput {
            listen_port: 8080,
            target_host: "10.0.0.9".into(),
            target_port: 80,
            protocol: "tcp".into(),
            enabled: true,
        };
        assert_eq!(input.validate().unwrap(), ("10.0.0.9".parse().unwrap(), 80));
        assert_eq!(
            ForwardInput {
                listen_port: 22,
                ..input.clone()
            }
            .validate()
            .unwrap_err()
            .code(),
            "forward_port_out_of_range"
        );
        assert_eq!(
            ForwardInput {
                target_host: "example.com".into(),
                ..input.clone()
            }
            .validate()
            .unwrap_err()
            .code(),
            "invalid_target_host"
        );
        assert_eq!(
            ForwardInput {
                protocol: "icmp".into(),
                ..input
            }
            .validate()
            .unwrap_err()
            .code(),
            "invalid_protocol"
        );
        assert!(port_in_spec("8000:9000", 8500));
        assert!(!port_in_spec("8000:9000", 9001));
    }

    #[test]
    fn scan_score_reflects_findings() {
        let pass = item("ok", "OK", "info", "pass", "", "", None);
        let high = item("h", "High", "high", "fail", "", "", None);
        let low = item("l", "Low", "low", "warning", "", "", None);
        assert_eq!(scan_score(std::slice::from_ref(&pass)), 100);
        assert_eq!(scan_score(&[pass, high, low]), 77);
    }
}
