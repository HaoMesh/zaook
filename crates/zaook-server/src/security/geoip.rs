//! GeoIP 地区访问控制：按国家 CIDR 区域文件生成 nftables `inet zaook_geoip` 表。
use std::{
    collections::BTreeSet,
    env,
    fmt::Write as _,
    fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};

use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use ipnet::IpNet;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

use super::{CMD_TIMEOUT, GUARD_MESSAGE, bad_request, invalid, protected_reason, ssh_client_ips};
use crate::{
    api::{ApiResponse, FileAccess},
    auth::now_unix,
    error::AppError,
    network::FIREWALL_WRITE_LOCK,
};

const TABLE: &str = "zaook_geoip";
const SETTING_KEY: &str = "security.geoip";
const MAX_COUNTRIES: usize = 64;
const MAX_CUSTOM: usize = 1024;
const MAX_ZONE_CIDRS: usize = 100_000;
const MAX_ZONE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct GeoCidrItem {
    pub country: String,
    pub cidr: String,
    #[serde(default)]
    pub comment: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct GeoIpStatus {
    pub available: bool,
    pub enabled: bool,
    pub active: bool,
    pub mode: String,
    pub countries: Vec<String>,
    pub custom_cidrs: Vec<GeoCidrItem>,
    pub loaded_zones: Vec<String>,
    pub detail: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Policy {
    enabled: bool,
    mode: String,
    countries: Vec<String>,
    custom_cidrs: Vec<GeoCidrItem>,
    #[serde(default)]
    updated_at: i64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "deny".into(),
            countries: Vec::new(),
            custom_cidrs: Vec::new(),
            updated_at: 0,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PutBody {
    enabled: bool,
    mode: String,
    countries: Vec<String>,
    custom_cidrs: Vec<GeoCidrItem>,
    confirm: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportBody {
    country: String,
    cidrs: Vec<String>,
}

fn valid_country(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn canonical_cidr(text: &str) -> Option<IpNet> {
    let text = text.trim();
    let net = text
        .parse::<IpNet>()
        .or_else(|_| text.parse::<IpAddr>().map(IpNet::from))
        .ok()?;
    (net.prefix_len() > 0).then(|| net.trunc())
}

fn geoip_dir(data_dir: &Path) -> PathBuf {
    env::var_os("ZAOOK_GEOIP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join("geoip"))
}

fn data_dir(access: &FileAccess) -> PathBuf {
    access
        .state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_owned()
}

fn nft_bin() -> PathBuf {
    env::var_os("ZAOOK_NFT_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "nft".into())
}

fn lockout() -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, "lockout_guard", GUARD_MESSAGE)
}

impl PutBody {
    fn validated(self) -> Result<Policy, AppError> {
        if !self.confirm {
            return Err(invalid("confirmation_required", "请确认修改地区访问控制"));
        }
        if !matches!(self.mode.as_str(), "deny" | "allow") {
            return Err(invalid("invalid_geoip_mode", "模式仅支持 deny 或 allow"));
        }
        if self.countries.len() > MAX_COUNTRIES || self.custom_cidrs.len() > MAX_CUSTOM {
            return Err(invalid("geoip_limit", "国家或自定义网段数量超出限制"));
        }
        let mut countries = BTreeSet::new();
        for code in &self.countries {
            if !valid_country(code) {
                return Err(invalid(
                    "invalid_country",
                    "国家代码必须为 ISO-3166-1 alpha-2 两位大写字母",
                ));
            }
            countries.insert(code.clone());
        }
        let mut custom = Vec::new();
        let mut seen = BTreeSet::new();
        for item in self.custom_cidrs {
            if !valid_country(&item.country) {
                return Err(invalid(
                    "invalid_country",
                    "国家代码必须为 ISO-3166-1 alpha-2 两位大写字母",
                ));
            }
            let Some(net) = canonical_cidr(&item.cidr) else {
                return Err(invalid(
                    "invalid_cidr",
                    "CIDR 无效，仅支持 IPv4 / IPv6 网段且不允许 /0",
                ));
            };
            let comment = crate::audit::sanitize_text(item.comment.trim());
            if comment.chars().count() > 128 {
                return Err(invalid("invalid_comment", "备注最多 128 个字符"));
            }
            if seen.insert(net) {
                custom.push(GeoCidrItem {
                    country: item.country,
                    cidr: net.to_string(),
                    comment,
                });
            }
        }
        Ok(Policy {
            enabled: self.enabled,
            mode: self.mode,
            countries: countries.into_iter().collect(),
            custom_cidrs: custom,
            updated_at: 0,
        })
    }
}

/// 区域文件内容：每行一个 CIDR，允许空行与 `#` 注释；非法行直接忽略。
fn parse_zone(text: &str) -> Vec<IpNet> {
    let mut set = BTreeSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(net) = canonical_cidr(line) {
            set.insert(net);
            if set.len() >= MAX_ZONE_CIDRS {
                break;
            }
        }
    }
    set.into_iter().collect()
}

fn load_zone(dir: &Path, country: &str) -> Option<Vec<IpNet>> {
    if !valid_country(country) {
        return None;
    }
    let path = dir.join(format!("{country}.zone"));
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ZONE_BYTES {
        return None;
    }
    Some(parse_zone(&fs::read_to_string(path).ok()?))
}

/// 汇总策略的全部网段与实际加载到的区域。
fn collect_nets(policy: &Policy, dir: &Path) -> (Vec<IpNet>, Vec<String>) {
    let mut nets = BTreeSet::new();
    let mut loaded = Vec::new();
    for country in &policy.countries {
        if let Some(zone) = load_zone(dir, country) {
            loaded.push(country.clone());
            nets.extend(zone);
        }
    }
    for item in &policy.custom_cidrs {
        if let Some(net) = canonical_cidr(&item.cidr) {
            nets.insert(net);
        }
    }
    (nets.into_iter().collect(), loaded)
}

/// 防误锁：若策略会拦截任一非受保护的当前客户端 IP，则返回 true。
fn would_block(policy: &Policy, nets: &[IpNet], clients: &[IpAddr]) -> bool {
    if !policy.enabled {
        return false;
    }
    clients.iter().any(|ip| {
        if protected_reason(*ip, &[]).is_some() {
            return false;
        }
        let inside = nets.iter().any(|n| n.contains(ip));
        if policy.mode == "deny" {
            inside
        } else {
            !inside
        }
    })
}

fn client_ips(access_ip: &str) -> Vec<IpAddr> {
    let mut ips = ssh_client_ips();
    if let Ok(ip) = access_ip.parse::<IpAddr>()
        && !ips.contains(&ip)
    {
        ips.push(ip);
    }
    ips
}

fn render_set(out: &mut String, name: &str, kind: &str, nets: &[&IpNet]) {
    let _ = writeln!(
        out,
        "set {name} {{\ntype {kind}\nflags interval\nauto-merge"
    );
    if !nets.is_empty() {
        let list: Vec<String> = nets.iter().map(|n| n.to_string()).collect();
        let _ = writeln!(out, "elements = {{ {} }}", list.join(", "));
    }
    out.push_str("}\n");
}

/// 生成原子 nft 批处理：先确保表存在再删除，随后重建；关闭时仅删除。
fn render_script(policy: &Policy, nets: &[IpNet]) -> String {
    let mut out = format!("add table inet {TABLE}\ndelete table inet {TABLE}\n");
    if !policy.enabled {
        return out;
    }
    let v4: Vec<&IpNet> = nets.iter().filter(|n| matches!(n, IpNet::V4(_))).collect();
    let v6: Vec<&IpNet> = nets.iter().filter(|n| matches!(n, IpNet::V6(_))).collect();
    let _ = writeln!(out, "table inet {TABLE} {{");
    render_set(&mut out, "zones4", "ipv4_addr", &v4);
    render_set(&mut out, "zones6", "ipv6_addr", &v6);
    out.push_str("chain input {\ntype filter hook input priority -10; policy accept;\n");
    out.push_str("iif \"lo\" accept\nct state established,related accept\n");
    out.push_str("ip saddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, 100.64.0.0/10 } accept\n");
    out.push_str("ip6 saddr { fc00::/7, fe80::/10 } accept\n");
    for ip in ssh_client_ips() {
        let family = if ip.is_ipv4() { "ip" } else { "ip6" };
        let _ = writeln!(out, "{family} saddr {ip} accept");
    }
    if policy.mode == "deny" {
        out.push_str("ip saddr @zones4 drop\nip6 saddr @zones6 drop\n");
    } else {
        out.push_str("ip saddr @zones4 accept\nip6 saddr @zones6 accept\n");
        out.push_str("meta nfproto { ipv4, ipv6 } drop\n");
    }
    out.push_str("}\n}\n");
    out
}

async fn nft_apply(script: &str) -> Result<(), AppError> {
    let failed = || {
        AppError::api(
            StatusCode::BAD_GATEWAY,
            "geoip_apply_failed",
            "应用地区访问控制规则失败，请检查 nft 版本与权限",
        )
    };
    let mut child = Command::new(nft_bin())
        .args(["-f", "-"])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| unavailable())?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let bytes = script.as_bytes().to_vec();
    let result = timeout(CMD_TIMEOUT, async move {
        stdin.write_all(&bytes).await?;
        drop(stdin);
        child.wait().await
    })
    .await
    .map_err(|_| {
        AppError::api(
            StatusCode::GATEWAY_TIMEOUT,
            "geoip_timeout",
            "地区访问控制操作超时，请刷新确认状态",
        )
    })?
    .map_err(|_| failed())?;
    if result.success() {
        Ok(())
    } else {
        Err(failed())
    }
}

fn unavailable() -> AppError {
    AppError::api(
        StatusCode::SERVICE_UNAVAILABLE,
        "geoip_unavailable",
        "无法执行 nft，请检查 nftables 安装与权限",
    )
}

/// 返回 (nft 可执行, 表是否存在)。
async fn nft_probe() -> (bool, bool) {
    let mut cmd = Command::new(nft_bin());
    cmd.args(["list", "table", "inet", TABLE])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match timeout(CMD_TIMEOUT, cmd.status()).await {
        Ok(Ok(status)) => (true, status.success()),
        _ => (false, false),
    }
}

async fn load_policy(access: &FileAccess) -> Result<Policy, AppError> {
    let raw: Option<String> = access
        .state
        .db
        .with_conn(|c| {
            c.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![SETTING_KEY],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
        .await?;
    Ok(raw
        .and_then(|text| serde_json::from_str::<Policy>(&text).ok())
        .unwrap_or_default())
}

async fn save_policy(access: &FileAccess, policy: &Policy) -> Result<(), AppError> {
    let text = serde_json::to_string(policy).map_err(|e| AppError::Internal(e.to_string()))?;
    let now = policy.updated_at;
    access
        .state
        .db
        .with_conn(move |c| {
            c.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![SETTING_KEY, text, now],
            )?;
            Ok(())
        })
        .await
}

async fn snapshot(access: &FileAccess) -> Result<GeoIpStatus, AppError> {
    let policy = load_policy(access).await?;
    let dir = geoip_dir(&data_dir(access));
    let (_, loaded) = collect_nets(&policy, &dir);
    let (available, active) = nft_probe().await;
    let detail = if !available {
        "无法执行 nft，请检查 nftables 安装与权限".to_owned()
    } else if policy.enabled && !active {
        "策略已启用但运行时规则未加载，请重新保存以应用（规则重启后需重新应用）".to_owned()
    } else if policy.enabled && loaded.len() < policy.countries.len() {
        "部分国家的区域文件缺失，请先导入对应 .zone 文件".to_owned()
    } else {
        "规则仅运行时生效，受保护的本机 / 局域网 / 当前 SSH 来源始终放行".to_owned()
    };
    Ok(GeoIpStatus {
        available,
        enabled: policy.enabled,
        active,
        mode: policy.mode,
        countries: policy.countries,
        custom_cidrs: policy.custom_cidrs,
        loaded_zones: loaded,
        detail,
        updated_at: policy.updated_at,
    })
}

fn reply(value: impl Serialize) -> Json<ApiResponse<Value>> {
    Json(ApiResponse {
        data: serde_json::to_value(value).unwrap_or(json!({})),
    })
}

pub(super) async fn get(access: FileAccess) -> Result<Json<ApiResponse<Value>>, AppError> {
    Ok(reply(snapshot(&access).await?))
}

pub(super) async fn put(
    access: FileAccess,
    payload: Result<Json<PutBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let mut detail = json!({});
    let result = async {
        let Json(body) = payload.map_err(bad_request)?;
        detail = json!({
            "enabled": body.enabled, "mode": body.mode,
            "countries": body.countries, "custom_count": body.custom_cidrs.len(),
        });
        let mut policy = body.validated()?;
        let dir = geoip_dir(&data_dir(&access));
        let (nets, _) = collect_nets(&policy, &dir);
        if would_block(&policy, &nets, &client_ips(&access.ip)) {
            return Err(lockout());
        }
        policy.updated_at = now_unix();
        let _guard = FIREWALL_WRITE_LOCK.lock().await;
        nft_apply(&render_script(&policy, &nets)).await?;
        save_policy(&access, &policy).await?;
        drop(_guard);
        Ok::<_, AppError>(reply(snapshot(&access).await?))
    }
    .await;
    access
        .audited("firewall.geoip.update", TABLE, detail, started, result)
        .await
}

/// 清洗并原子写入 `<dir>/<CC>.zone`，返回写入的 CIDR 数量。
fn write_zone(dir: &Path, country: &str, cidrs: &[String]) -> Result<usize, AppError> {
    if !valid_country(country) {
        return Err(invalid(
            "invalid_country",
            "国家代码必须为 ISO-3166-1 alpha-2 两位大写字母",
        ));
    }
    if cidrs.is_empty() || cidrs.len() > MAX_ZONE_CIDRS {
        return Err(invalid("geoip_limit", "CIDR 数量需在 1 到 100000 之间"));
    }
    let mut set = BTreeSet::new();
    for text in cidrs {
        let Some(net) = canonical_cidr(text) else {
            return Err(invalid(
                "invalid_cidr",
                "CIDR 无效，仅支持 IPv4 / IPv6 网段且不允许 /0",
            ));
        };
        set.insert(net);
    }
    let io_err = |_: io::Error| AppError::Internal("geoip zone write failed".into());
    fs::create_dir_all(dir).map_err(io_err)?;
    let mut body = String::new();
    for net in &set {
        let _ = writeln!(body, "{net}");
    }
    let tmp = dir.join(format!(".{country}.zone.tmp"));
    fs::write(&tmp, body).map_err(io_err)?;
    fs::rename(&tmp, dir.join(format!("{country}.zone"))).map_err(io_err)?;
    Ok(set.len())
}

pub(super) async fn import_zone(
    access: FileAccess,
    payload: Result<Json<ImportBody>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let mut target = String::new();
    let mut detail = json!({});
    let result = async {
        let Json(body) = payload.map_err(bad_request)?;
        target = body.country.clone();
        detail = json!({"country": body.country, "cidrs": body.cidrs.len()});
        let dir = geoip_dir(&data_dir(&access));
        let country = body.country.clone();
        let cidrs = body.cidrs;
        let count = tokio::task::spawn_blocking(move || write_zone(&dir, &country, &cidrs))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
        Ok::<_, AppError>(reply(json!({"country": body.country, "count": count})))
    }
    .await;
    access
        .audited("firewall.geoip.import", &target, detail, started, result)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(mode: &str) -> PutBody {
        serde_json::from_value(json!({
            "enabled": true, "mode": mode, "confirm": true,
            "countries": ["CN", "US"],
            "custom_cidrs": [{"country":"RU","cidr":"198.51.100.77/24","comment":"x"}]
        }))
        .unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("zaook-geoip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn validation() {
        let p = body("deny").validated().unwrap();
        assert_eq!(p.custom_cidrs[0].cidr, "198.51.100.0/24");
        let mut b = body("deny");
        b.confirm = false;
        assert!(b.validated().is_err());
        assert!(body("block").validated().is_err());
        let mut b = body("deny");
        b.countries.push("cn".into());
        assert!(b.validated().is_err());
        let mut b = body("deny");
        b.custom_cidrs[0].cidr = "0.0.0.0/0".into();
        assert!(b.validated().is_err());
        let mut b = body("deny");
        b.custom_cidrs[0].cidr = "1.2.3.4; flush ruleset".into();
        assert!(b.validated().is_err());
        assert!(valid_country("CN") && !valid_country("CHN") && !valid_country("C1"));
    }

    #[test]
    fn script_generation() {
        let nets: Vec<IpNet> = ["198.51.100.0/24", "2001:db8::/32"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let mut p = body("deny").validated().unwrap();
        let s = render_script(&p, &nets);
        assert!(s.starts_with("add table inet zaook_geoip\ndelete table inet zaook_geoip\n"));
        assert!(s.contains("elements = { 198.51.100.0/24 }"));
        assert!(s.contains("elements = { 2001:db8::/32 }"));
        assert!(s.contains("ip saddr @zones4 drop"));
        p.mode = "allow".into();
        let s = render_script(&p, &nets);
        assert!(s.contains("ip saddr @zones4 accept"));
        assert!(s.contains("meta nfproto { ipv4, ipv6 } drop"));
        p.enabled = false;
        assert_eq!(
            render_script(&p, &nets),
            "add table inet zaook_geoip\ndelete table inet zaook_geoip\n"
        );
    }

    #[test]
    fn anti_lockout() {
        let nets: Vec<IpNet> = vec!["203.0.113.0/24".parse().unwrap()];
        let client: Vec<IpAddr> = vec!["203.0.113.9".parse().unwrap()];
        let mut p = body("deny").validated().unwrap();
        assert!(would_block(&p, &nets, &client));
        assert!(!would_block(&p, &[], &client));
        p.mode = "allow".into();
        assert!(!would_block(&p, &nets, &client));
        assert!(would_block(&p, &[], &client));
        let lan: Vec<IpAddr> = vec!["192.168.1.5".parse().unwrap()];
        assert!(!would_block(&p, &[], &lan));
        p.enabled = false;
        assert!(!would_block(&p, &[], &client));
    }

    #[test]
    fn zone_import() {
        let dir = temp("import");
        let n = write_zone(
            &dir,
            "CN",
            &[
                "1.0.1.5/24".into(),
                "1.0.1.0/24".into(),
                "2001:db8::1/32".into(),
            ],
        )
        .unwrap();
        assert_eq!(n, 2);
        let text = fs::read_to_string(dir.join("CN.zone")).unwrap();
        assert_eq!(text, "1.0.1.0/24\n2001:db8::/32\n");
        assert_eq!(load_zone(&dir, "CN").unwrap().len(), 2);
        assert!(write_zone(&dir, "cn", &["1.0.0.0/8".into()]).is_err());
        assert!(write_zone(&dir, "../", &["1.0.0.0/8".into()]).is_err());
        assert!(write_zone(&dir, "CN", &["0.0.0.0/0".into()]).is_err());
        assert!(write_zone(&dir, "CN", &[]).is_err());
        assert!(load_zone(&dir, "US").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
