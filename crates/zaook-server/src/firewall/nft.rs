//! 仅管理运行时 inet zaook_filter 表中由本模块写入的入站规则。
//! nft 的 JSON 输入不会把备注作为命令解析；首次建表、建链和加规则同批提交。
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    AppError, Backend, Change, Rule, RuleInput, Status, StatusCode, TIMEOUT, checked_output,
    command, invalid, run,
};

const TABLE: &str = "zaook_filter";
const CHAIN: &str = "input";
const MARKER: &str = "zaook:";

fn incompatible() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "nft_incompatible",
        "无法确认 nftables 自管表结构，请检查 inet zaook_filter",
    )
}

async fn list(bin: &Path, args: &[&str]) -> Result<Vec<Value>, AppError> {
    #[derive(serde::Deserialize)]
    struct Listing {
        nftables: Vec<Value>,
    }
    let output = run(bin, args).await?;
    serde_json::from_str::<Listing>(&output)
        .map(|listing| listing.nftables)
        .map_err(|_| incompatible())
}

fn own_table(entry: &Value) -> bool {
    entry["table"]["family"] == "inet" && entry["table"]["name"] == TABLE
}

pub(super) async fn status(bin: &Path) -> Result<Status, AppError> {
    let mut status = Status {
        backend: Backend::Nftables,
        available: true,
        ..Status::default()
    };
    // 不把权限错误或读取失败误判为表不存在。
    if !list(bin, &["-j", "list", "tables"])
        .await?
        .iter()
        .any(own_table)
    {
        return Ok(status);
    }
    let entries = list(bin, &["-j", "-n", "-a", "list", "table", "inet", TABLE]).await?;
    if !entries
        .iter()
        .any(|entry| own_table(entry) && entry["table"]["flags"].is_null())
        || !entries.iter().any(|entry| {
            let chain = &entry["chain"];
            chain["family"] == "inet"
                && chain["table"] == TABLE
                && chain["name"] == CHAIN
                && chain["type"] == "filter"
                && chain["hook"] == "input"
                && chain["prio"] == 0
                && chain["policy"] == "accept"
        })
    {
        return Err(incompatible());
    }
    status.active = true;
    status.rules = entries
        .iter()
        .filter_map(|entry| parse_rule(&entry["rule"]))
        .collect();
    Ok(status)
}

fn payload(protocol: &str, field: &str, right: Value) -> Value {
    json!({"match": {
        "op": "==", "left": {"payload": {"protocol": protocol, "field": field}}, "right": right
    }})
}

// 输入已通过 RuleInput::validate，按十进制数值提交端口和前缀长度。
fn expressions(input: &RuleInput) -> Vec<Value> {
    let mut expr = Vec::with_capacity(3);
    if !input.source.is_empty() {
        let family = if input.source.contains(':') {
            "ip6"
        } else {
            "ip"
        };
        let source = match input.source.split_once('/') {
            Some((addr, len)) => json!({"prefix":{"addr":addr,"len":len.parse::<u8>().unwrap()}}),
            None => json!(input.source),
        };
        expr.push(payload(family, "saddr", source));
    }
    let port = match input.port.split_once(':') {
        Some((lo, hi)) => {
            let lo = lo.parse::<u16>().unwrap();
            let hi = hi.parse::<u16>().unwrap();
            if lo == hi {
                json!(lo)
            } else {
                json!({"range":[lo, hi]})
            }
        }
        None => json!(input.port.parse::<u16>().unwrap()),
    };
    expr.push(payload(&input.protocol, "dport", port));
    expr.push(if input.action == "allow" {
        json!({"accept":null})
    } else {
        json!({"drop":null})
    });
    expr
}

fn parse_rule(rule: &Value) -> Option<Rule> {
    if rule["family"] != "inet" || rule["table"] != TABLE || rule["chain"] != CHAIN {
        return None;
    }
    let handle = rule["handle"].as_u64().filter(|h| *h > 0)?;
    let comment = rule["comment"].as_str()?.strip_prefix(MARKER)?;
    let expr = rule["expr"].as_array()?;
    let (source, port, verdict) = match expr.as_slice() {
        [port, verdict] => (String::new(), port, verdict),
        [source, port, verdict] => {
            let right = &source["match"]["right"];
            let address = match right.as_str() {
                Some(ip) => ip.to_owned(),
                None => {
                    let prefix = &right["prefix"];
                    format!("{}/{}", prefix["addr"].as_str()?, prefix["len"].as_u64()?)
                }
            };
            (address, port, verdict)
        }
        _ => return None,
    };
    let protocol = port["match"]["left"]["payload"]["protocol"].as_str()?;
    let right = &port["match"]["right"];
    let port = match right.as_u64() {
        Some(n) => n.to_string(),
        None => {
            let [lo, hi] = right["range"].as_array()?.as_slice() else {
                return None;
            };
            format!("{}:{}", lo.as_u64()?, hi.as_u64()?)
        }
    };
    let input = RuleInput {
        action: if verdict.get("accept").is_some() {
            "allow"
        } else {
            "deny"
        }
        .into(),
        protocol: protocol.into(),
        port,
        source,
        comment: comment.into(),
    }
    .validate()
    .ok()?;
    // 逐项核对完整表达式，拒绝 sport、!=、额外条件/动作等不能无损表示的规则。
    if expressions(&input) != *expr {
        return None;
    }
    // 重建表或外部 replace 可能复用 handle；让旧页面的删除请求失效。
    let digest = Sha256::digest(rule.to_string().as_bytes());
    Some(Rule {
        id: format!("nft:{handle}:{}", hex::encode(&digest[..16])),
        action: input.action,
        protocol: input.protocol,
        port: input.port,
        source: input.source,
        comment: input.comment,
    })
}

fn transaction(active: bool, change: &Change) -> Result<Value, AppError> {
    let mut commands = Vec::new();
    match change {
        Change::Add(input) => {
            let comment = format!("{MARKER}{}", input.comment);
            if comment.len() > 127 {
                return Err(invalid(
                    "invalid_comment",
                    "nftables 备注最多 121 个 UTF-8 字节",
                ));
            }
            if !active {
                commands.push(json!({"create":{"table":{"family":"inet","name":TABLE}}}));
                commands.push(json!({"create":{"chain":{
                    "family":"inet","table":TABLE,"name":CHAIN,"type":"filter",
                    "hook":"input","prio":0,"policy":"accept"
                }}}));
            }
            commands.push(json!({"add":{"rule":{
                "family":"inet","table":TABLE,"chain":CHAIN,
                "expr":expressions(input),"comment":comment
            }}}));
        }
        Change::Delete(id) => {
            // 调用方在写锁内与当前自管规则的完整 id 比对后才进入这里。
            let handle = id
                .strip_prefix("nft:")
                .and_then(|s| s.split_once(':'))
                .and_then(|(h, _)| h.parse::<u64>().ok())
                .ok_or_else(|| invalid("invalid_rule_id", "规则标识无效"))?;
            commands.push(json!({"delete":{"rule":{
                "family":"inet","table":TABLE,"chain":CHAIN,"handle":handle
            }}}));
        }
        Change::Toggle(_) | Change::Reload => {
            return Err(invalid(
                "unsupported_operation",
                "nftables 自管表不支持全局启停或重载",
            ));
        }
    }
    Ok(json!({"nftables":commands}))
}

pub(super) async fn apply(bin: &Path, active: bool, change: &Change) -> Result<Status, AppError> {
    let batch = transaction(active, change)?.to_string();
    checked_output(command(bin, &["-j", "-f", "-"], TIMEOUT, Some(batch.as_bytes())).await?)?;
    status(bin).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firewall::Bins;
    use std::{env, fs, os::unix::fs::PermissionsExt};

    fn add(source: &str, port: &str, comment: &str) -> Change {
        Change::Add(
            RuleInput {
                action: "allow".into(),
                protocol: "tcp".into(),
                source: source.into(),
                port: port.into(),
                comment: comment.into(),
            }
            .validate()
            .unwrap(),
        )
    }

    fn example() -> Value {
        json!({
            "family":"inet", "table":"zaook_filter", "chain":"input", "handle":12,
            "comment":"zaook:供应商",
            "expr":[
                {"match":{"op":"==","left":{"payload":{"protocol":"ip6","field":"saddr"}},
                    "right":{"prefix":{"addr":"2001:db8::","len":64}}}},
                {"match":{"op":"==","left":{"payload":{"protocol":"udp","field":"dport"}},
                    "right":{"range":[8000,9000]}}},
                {"drop":null}
            ]
        })
    }

    #[test]
    fn only_recognizes_managed_input_rules_and_binds_id_to_content() {
        let mut value = example();
        let rule = parse_rule(&value).unwrap();
        assert_eq!(rule.action, "deny");
        assert_eq!(rule.protocol, "udp");
        assert_eq!(rule.port, "8000:9000");
        assert_eq!(rule.source, "2001:db8::/64");
        assert_eq!(rule.comment, "供应商");
        value["expr"][2] = json!({"accept":null});
        assert_ne!(parse_rule(&value).unwrap().id, rule.id);
        for (pointer, foreign) in [
            ("/comment", json!("manual")),
            ("/family", json!("ip6")),
            ("/table", json!("zaook_docker_guard")),
            ("/chain", json!("forward")),
            ("/handle", json!("12; flush ruleset")),
            ("/expr/0/match/op", json!("!=")),
            ("/expr/1/match/left/payload/field", json!("sport")),
            ("/expr/1/match/right/range/1", json!(65536)),
            ("/expr/2", json!({"return":null})),
        ] {
            let mut foreign_rule = example();
            *foreign_rule.pointer_mut(pointer).unwrap() = foreign;
            assert!(parse_rule(&foreign_rule).is_none(), "{pointer}");
        }
    }

    #[test]
    fn validates_byte_limit_and_keeps_comments_as_data() {
        let comment = r#"办公区"; flush ruleset; #"#;
        let batch = transaction(false, &add("192.0.2.1", "0080:80", comment)).unwrap();
        let commands = batch["nftables"].as_array().unwrap();
        assert_eq!(commands.len(), 3);
        assert_eq!(
            commands[0],
            json!({"create":{"table":{"name":"zaook_filter","family":"inet"}}})
        );
        let chain = &commands[1]["create"]["chain"];
        assert_eq!(chain["hook"], "input");
        assert_eq!(chain["policy"], "accept");
        let rule = &commands[2]["add"]["rule"];
        assert_eq!(rule["comment"], format!("zaook:{comment}"));
        assert_eq!(rule["expr"][0]["match"]["right"], "192.0.2.1");
        assert_eq!(rule["expr"][1]["match"]["right"], 80);
        assert_eq!(rule["expr"][2], json!({"accept":null}));
        assert_eq!(
            transaction(true, &add("*", "443", &"界".repeat(41)))
                .unwrap_err()
                .code(),
            "invalid_comment"
        );
    }

    #[tokio::test]
    async fn fallback_rereads_ownership_under_lock_and_never_toggles_nft() {
        let dir = env::temp_dir().join(format!("zaook-nft-{}", crate::auth::random_hex(8)));
        fs::create_dir(&dir).unwrap();
        let bin = dir.join("nft");
        fs::write(
            &bin,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
    "-j list tables") cat tables ;;
    "-j -n -a list table inet zaook_filter") cat rules ;;
    "-j -f -") cat > batch ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let bins = Bins {
            ufw: dir.join("missing"),
            firewalld: dir.join("missing"),
            systemctl: dir.join("missing"),
            nft: bin,
        };
        fs::write(
            dir.join("tables"),
            r#"{"nftables":[{"table":{"family":"ip","name":"zaook_filter"}}]}"#,
        )
        .unwrap();
        let empty = bins.status().await;
        assert_eq!(empty.backend, Backend::Nftables);
        assert!(empty.available && !empty.active);
        let table = json!({"table":{"family":"inet","name":"zaook_filter"}});
        fs::write(dir.join("tables"), json!({"nftables":[table]}).to_string()).unwrap();
        let mut listing = json!({"nftables":[table,{"chain":{
            "family":"inet","table":"zaook_filter","name":"input","type":"filter",
            "hook":"input","prio":0,"policy":"accept"
        }},{"rule":example()}]});
        let rules = dir.join("rules");
        fs::write(&rules, listing.to_string()).unwrap();
        let mut current = bins.status().await;
        assert!(current.active);
        let delete = Change::Delete(current.rules.pop().unwrap().id);
        listing["nftables"][2]["rule"]["comment"] = json!("zaook:换了规则");
        fs::write(&rules, listing.to_string()).unwrap();
        assert_eq!(
            bins.apply(&delete).await.unwrap_err().status(),
            StatusCode::NOT_FOUND
        );
        for change in [Change::Toggle(true), Change::Toggle(false), Change::Reload] {
            assert_eq!(
                bins.apply(&change).await.unwrap_err().code(),
                "unsupported_operation"
            );
        }
        let mut deny = add("*", "22", "");
        if let Change::Add(input) = &mut deny {
            input.action = "deny".into();
        }
        assert_eq!(bins.apply(&deny).await.unwrap_err().code(), "lockout_guard");
        let batch = dir.join("batch");
        assert!(!batch.exists());
        let id = bins.status().await.rules.pop().unwrap().id;
        bins.apply(&Change::Delete(id)).await.unwrap();
        let sent: Value = serde_json::from_slice(&fs::read(batch).unwrap()).unwrap();
        assert_eq!(
            sent,
            json!({"nftables":[{"delete":{"rule":{
                "family":"inet","table":"zaook_filter","chain":"input","handle":12
            }}}]})
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
