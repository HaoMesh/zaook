//! 只管理运行时的 Docker DNAT 转发；不改变主机 INPUT 或 Docker 的放行策略。
use std::{collections::HashSet, env, fmt::Write, io, net::IpAddr, process::Stdio, time::Instant};

use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

use super::{CMD_TIMEOUT, bad_request, invalid};
use crate::{
    api::{ApiResponse, FileAccess},
    error::AppError,
    network::{FIREWALL_WRITE_LOCK, valid_source},
};

const TABLE: &str = "zaook_docker_guard";
const MAX_ITEMS: usize = 256;
const OUTPUT_LIMIT: u64 = 128 * 1024;
const DETAIL: &str = "仅保护转发到 docker0 和应用时已存在的 br-<12位十六进制> 网桥的外部 DNAT 流量，按原始宿主机端口匹配。新增网桥后请重新应用；规则仅运行时生效，重启后可能丢失。";

#[derive(Debug, Deserialize, Serialize, Eq, Hash, PartialEq)]
#[serde(deny_unknown_fields)]
struct Port {
    port: u16,
    protocol: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    enabled: bool,
    ports: Vec<Port>,
    allowlist: Vec<String>,
    confirm: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Rules {
    ports: Vec<Port>,
    allowlist: Vec<String>,
    bridges: Vec<String>,
}

struct Existing {
    handle: u64,
    rules: Rules,
}

fn canonical_source(source: &str) -> Option<String> {
    if !valid_source(source) {
        return None;
    }
    let net = source
        .parse::<IpAddr>()
        .map(IpNet::from)
        .or_else(|_| source.parse::<IpNet>())
        .ok()?;
    if net.prefix_len() == net.max_prefix_len() {
        Some(net.addr().to_string())
    } else {
        Some(net.trunc().to_string())
    }
}

fn docker_bridge(name: &str) -> bool {
    // br-* 也可能是宿主机的 LAN 桥，绝不能按前缀通配。
    name.strip_prefix("br-").is_some_and(|id| {
        id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

async fn bridges() -> io::Result<Vec<String>> {
    let mut names = vec!["docker0".to_owned()];
    let mut dirs = tokio::fs::read_dir("/sys/class/net").await?;
    while let Some(entry) = dirs.next_entry().await? {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if docker_bridge(&name) && tokio::fs::try_exists(entry.path().join("bridge")).await? {
            if names.len() == MAX_ITEMS {
                return Err(io::Error::other("too many bridges"));
            }
            names.push(name);
        }
    }
    names[1..].sort_unstable();
    Ok(names)
}

impl Input {
    fn validated(self) -> Result<Option<Rules>, AppError> {
        if !self.confirm {
            return Err(invalid(
                "confirmation_required",
                "请确认修改 Docker 端口保护",
            ));
        }
        if self.ports.len() > MAX_ITEMS || self.allowlist.len() > MAX_ITEMS {
            return Err(invalid("docker_guard_limit", "端口和白名单各最多 256 项"));
        }
        let mut seen = HashSet::new();
        if (self.enabled && self.ports.is_empty())
            || self.ports.iter().any(|p| {
                p.port == 0 || !matches!(p.protocol.as_str(), "tcp" | "udp") || !seen.insert(p)
            })
        {
            return Err(invalid(
                "invalid_guard_port",
                "请选择有效且不重复的 TCP / UDP 端口",
            ));
        }
        let mut allowlist = self.allowlist;
        for addr in &mut allowlist {
            *addr = canonical_source(addr).ok_or_else(|| {
                invalid(
                    "invalid_guard_source",
                    "白名单仅支持 IPv4 / IPv6 地址或 CIDR",
                )
            })?;
        }
        let mut sources = HashSet::new();
        if !allowlist.iter().all(|addr| sources.insert(addr)) {
            return Err(invalid("invalid_guard_source", "白名单地址重复"));
        }
        Ok(self.enabled.then_some(Rules {
            ports: self.ports,
            allowlist,
            bridges: Vec::new(),
        }))
    }
}

impl Rules {
    fn render(&self, out: &mut String) {
        writeln!(out, "table inet {TABLE} {{").unwrap();
        out.push_str("chain guard {\ntype filter hook forward priority -5; policy accept;\n");
        for bridge in &self.bridges {
            writeln!(out, "iifname \"{bridge}\" return").unwrap();
        }
        for bridge in &self.bridges {
            writeln!(
                out,
                "oifname \"{bridge}\" ct direction original ct status dnat jump protected"
            )
            .unwrap();
        }
        out.push_str("}\nchain protected {\n");
        for source in &self.allowlist {
            let family = if source.contains(':') { "ip6" } else { "ip" };
            writeln!(out, "{family} saddr {source} return").unwrap();
        }
        for Port { port, protocol } in &self.ports {
            writeln!(
                out,
                "meta l4proto {protocol} ct original proto-dst {port} drop"
            )
            .unwrap();
        }
        out.push_str("}\n}\n");
    }
}

// 仅识别本模块生成的完整表形状。若有人改动链、方向、白名单顺序或添加
// 其它规则，不能显示“保护中”，也不能在下次应用时覆盖不属于我们的内容。
fn parse_table(output: &str) -> Option<Existing> {
    let (_, id) = output.lines().next()?.rsplit_once(" # handle ")?;
    let handle = id.parse::<u64>().ok().filter(|id| *id != 0)?;
    let mut bridges = Vec::new();
    let mut ports = Vec::new();
    let mut allowlist = Vec::new();
    let mut table = String::new();
    for line in output.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let line = match line.rsplit_once(" # handle ") {
            Some((rule, id)) => {
                id.parse::<u64>().ok()?;
                rule
            }
            None => line,
        };
        writeln!(table, "{line}").unwrap();
        if let Some(rest) = line.strip_prefix("iifname \"") {
            let name = rest.strip_suffix("\" return")?;
            if bridges.is_empty() {
                if name != "docker0" {
                    return None;
                }
            } else if !docker_bridge(name)
                || bridges[1..]
                    .last()
                    .is_some_and(|n: &String| n.as_str() >= name)
            {
                return None;
            }
            bridges.push(name.to_owned());
        } else if let Some(rest) = line
            .strip_prefix("ip saddr ")
            .or_else(|| line.strip_prefix("ip6 saddr "))
        {
            allowlist.push(rest.strip_suffix(" return")?.to_owned());
        } else if let Some(rest) = line.strip_prefix("meta l4proto ") {
            let (protocol, port) = rest.split_once(" ct original proto-dst ")?;
            ports.push(Port {
                protocol: protocol.to_owned(),
                port: port.strip_suffix(" drop")?.parse().ok()?,
            });
        }
    }
    if bridges.is_empty() || bridges.len() > MAX_ITEMS {
        return None;
    }
    let mut rules = Input {
        enabled: true,
        confirm: true,
        ports,
        allowlist,
    }
    .validated()
    .ok()??;
    rules.bridges = bridges;
    let mut expected = String::new();
    rules.render(&mut expected);
    (expected == table).then_some(Existing { handle, rules })
}

fn unavailable() -> AppError {
    AppError::api(
        StatusCode::SERVICE_UNAVAILABLE,
        "docker_guard_unavailable",
        "无法读取 Docker 保护状态，请检查 nft、网桥与网络管理权限",
    )
}

async fn capture(pipe: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(io::Error::other("oversized nft output"));
    }
    Ok(bytes)
}

async fn nft(batch: Option<&str>) -> Result<Option<Existing>, AppError> {
    let mut cmd = Command::new(env::var_os("ZAOOK_NFT_BIN").unwrap_or_else(|| "nft".into()));
    if batch.is_some() {
        cmd.args(["-f", "-"]).stdin(Stdio::piped());
    } else {
        cmd.args(["-ay", "list", "table", "inet", TABLE])
            .stdin(Stdio::null());
    }
    let mut child = cmd
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| unavailable())?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let send = async move {
        if let (Some(mut pipe), Some(text)) = (stdin, batch) {
            pipe.write_all(text.as_bytes()).await?;
        }
        Ok::<_, io::Error>(())
    };
    let (status, stdout, stderr, ()) = timeout(CMD_TIMEOUT, async {
        tokio::try_join!(child.wait(), capture(stdout), capture(stderr), send)
    })
    .await
    .map_err(|_| {
        AppError::api(
            StatusCode::GATEWAY_TIMEOUT,
            "docker_guard_timeout",
            "Docker 保护操作超时，请刷新确认状态",
        )
    })?
    .map_err(|_| unavailable())?;

    if batch.is_some() {
        return if status.success() {
            Ok(None)
        } else {
            Err(AppError::api(
                StatusCode::BAD_GATEWAY,
                "docker_guard_apply_failed",
                "应用 Docker 保护规则失败，请检查 nft 版本与权限",
            ))
        };
    }
    if !status.success() {
        if stdout.is_empty()
            && stderr.starts_with(
                b"Error: No such file or directory\nlist table inet zaook_docker_guard\n",
            )
        {
            return Ok(None);
        }
        return Err(unavailable());
    }
    let value = std::str::from_utf8(&stdout).ok().and_then(parse_table);
    value.map(Some).ok_or_else(|| {
        AppError::api(
            StatusCode::CONFLICT,
            "docker_guard_conflict",
            "Docker 保护表结构未知，已拒绝覆盖，请人工检查 inet zaook_docker_guard",
        )
    })
}

fn response(state: Option<Existing>, available: bool, detail: &str) -> Json<ApiResponse<Value>> {
    let active = state.is_some();
    let rules = state.map(|s| s.rules).unwrap_or_default();
    Json(ApiResponse {
        data: json!({
            "active": active, "available": available, "detail": detail,
            "ports": rules.ports, "allowlist": rules.allowlist,
        }),
    })
}

pub(super) async fn get(_access: FileAccess) -> Json<ApiResponse<Value>> {
    match nft(None).await {
        Ok(state) => response(state, true, DETAIL),
        Err(err) if err.code() == "docker_guard_conflict" => response(
            None,
            false,
            "Docker 保护表结构未知，已拒绝覆盖，请人工检查 inet zaook_docker_guard",
        ),
        Err(_) => response(
            None,
            false,
            "无法读取 Docker 保护状态，请检查 nft 与网络管理权限",
        ),
    }
}

async fn apply(mut desired: Option<Rules>) -> Result<Json<ApiResponse<Value>>, AppError> {
    let _guard = FIREWALL_WRITE_LOCK.lock().await;
    let current = nft(None).await?;
    if let Some(rules) = &mut desired {
        rules.bridges = bridges().await.map_err(|_| unavailable())?;
    }
    if current.as_ref().map(|s| &s.rules) == desired.as_ref() {
        return Ok(response(current, true, DETAIL));
    }
    // 按读到的 handle 删除，避免并发替换后误删同名新表。单次 -f 事务失败整体回滚。
    let mut batch = String::new();
    if let Some(old) = current {
        writeln!(batch, "delete table inet handle {}", old.handle).unwrap();
    }
    if let Some(rules) = &desired {
        batch.push_str("create ");
        rules.render(&mut batch);
    }
    nft(Some(&batch)).await?;
    let actual = nft(None).await?;
    if actual.as_ref().map(|s| &s.rules) != desired.as_ref() {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "docker_guard_changed",
            "Docker 保护规则已变更，请刷新确认状态",
        ));
    }
    Ok(response(actual, true, DETAIL))
}

pub(super) async fn put(
    access: FileAccess,
    payload: Result<Json<Input>, JsonRejection>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let started = Instant::now();
    let mut detail = json!({});
    let result = async {
        let Json(input) = payload.map_err(bad_request)?;
        detail = json!({"enabled": input.enabled, "ports_count": input.ports.len(), "allowlist_count": input.allowlist.len()});
        let desired = input.validated()?;
        if let Some(rules) = &desired {
            detail["ports"] = json!(rules.ports);
            detail["allowlist"] = json!(rules.allowlist);
        }
        apply(desired).await
    }.await;
    access
        .audited(
            "firewall.docker_guard.update",
            TABLE,
            detail,
            started,
            result,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Input {
        serde_json::from_value(json!({
            "confirm":true,"enabled":true,
            "ports":[{"port":443,"protocol":"tcp"},{"port":443,"protocol":"udp"}],
            "allowlist":["192.0.2.99/24","2001:db8::abcd/64","::1/128"]
        }))
        .unwrap()
    }

    #[test]
    fn guard_does_not_accept_ambiguous_or_injected_values() {
        for addr in [
            "*",
            "0.0.0.0/33",
            "::1/129",
            "10.0.0.1\nflush ruleset",
            "1.2.3.4/+0",
            "eth0",
        ] {
            let mut request = input();
            request.allowlist.push(addr.to_owned());
            assert!(request.validated().is_err(), "{addr}");
        }
        for addr in ["0.0.0.0/0", "::/0", "192.0.2.1", "2001:db8::1/127"] {
            assert!(canonical_source(addr).is_some());
        }
        let mut request = input();
        request.allowlist.push("192.0.2.1/24".into());
        assert!(request.validated().is_err());
        let mut request = input();
        request.confirm = false;
        request.enabled = false;
        assert!(request.validated().is_err());
        let mut request = input();
        request.ports.clear();
        assert!(request.validated().is_err());
        let mut request = input();
        request.ports[0].port = 0;
        assert!(request.validated().is_err());
        let mut request = input();
        request.ports[0].protocol = "udp".to_owned();
        assert!(request.validated().is_err());
        let mut request = input();
        request.ports[0].protocol = "tcp; accept".to_owned();
        assert!(request.validated().is_err());
        let mut request = input();
        request.allowlist = vec!["::1".into(); MAX_ITEMS + 1];
        assert_eq!(
            request.validated().unwrap_err().code(),
            "docker_guard_limit"
        );
    }

    #[test]
    fn guard_refuses_drift_and_unrelated_bridges() {
        let mut rules = input().validated().unwrap().unwrap();
        assert_eq!(rules.allowlist, ["192.0.2.0/24", "2001:db8::/64", "::1"]);
        rules.bridges = vec!["docker0".into(), "br-0123456789ab".into()];
        let mut text = String::new();
        rules.render(&mut text);
        let listing = text.replacen("{\n", "{ # handle 42\n", 1);
        let parsed = parse_table(&listing).unwrap();
        assert_eq!(parsed.handle, 42);
        assert_eq!(parsed.rules, rules);
        for (from, to) in [
            ("br-0123456789ab", "br-lan"),
            ("br-0123456789ab", "br-*"),
            ("hook forward", "hook input"),
            ("ct direction original ", ""),
            ("ct status dnat ", ""),
            ("ct original proto-dst", "tcp dport"),
            (" drop", " accept"),
            ("ip saddr", "drop\nip saddr"),
            ("handle 42", "handle 1; flush ruleset"),
        ] {
            assert!(parse_table(&listing.replace(from, to)).is_none(), "{from}");
        }
    }

    #[test]
    fn empty_allowlist_drops_only_original_dnat_to_selected_bridges() {
        let mut request = input();
        request.allowlist.clear();
        let mut rules = request.validated().unwrap().unwrap();
        rules.bridges.push("docker0".into());
        let mut output = String::new();
        rules.render(&mut output);
        assert_eq!(
            output,
            concat!(
                "table inet zaook_docker_guard {\nchain guard {\n",
                "type filter hook forward priority -5; policy accept;\n",
                "iifname \"docker0\" return\n",
                "oifname \"docker0\" ct direction original ct status dnat jump protected\n",
                "}\nchain protected {\n",
                "meta l4proto tcp ct original proto-dst 443 drop\n",
                "meta l4proto udp ct original proto-dst 443 drop\n}\n}\n"
            )
        );
    }

    #[test]
    #[ignore = "requires nft and permission to create an isolated network namespace"]
    fn nft_round_trip_in_private_network_namespace() {
        use std::io::Write;
        let mut rules = input().validated().unwrap().unwrap();
        rules.bridges = vec!["docker0".into(), "br-0123456789ab".into()];
        let mut batch = String::from("create ");
        rules.render(&mut batch);
        let mut child = std::process::Command::new("unshare")
            .args([
                "--net",
                "--",
                "sh",
                "-ec",
                "nft -f - && nft -ay list table inet zaook_docker_guard",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(batch.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            parse_table(std::str::from_utf8(&output.stdout).unwrap())
                .unwrap()
                .rules,
            rules
        );
    }
}
