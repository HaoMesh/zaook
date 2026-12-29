//! UFW 的文本解析和写操作参数；不调用外部程序。
use super::rules::{FirewallRule, Operation, RuleError};

fn valid_id(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok_and(|n| n > 0)
}

fn parse_rule(line: &str) -> Option<FirewallRule> {
    let raw = line.trim();
    let (id, body) = if let Some(rest) = raw.strip_prefix('[') {
        let (number, body) = rest.split_once(']')?;
        let id = number.trim();
        if !valid_id(id) {
            return None;
        }
        (id, body)
    } else {
        // 无编号的 verbose 输出不能推测删除编号。
        ("", raw)
    };
    let mut fields = body.split_ascii_whitespace();
    let target = fields.next()?;
    let action = fields.find(|s| matches!(*s, "ALLOW" | "DENY" | "REJECT" | "LIMIT"))?;
    let mut source = fields.next()?;
    let direction = if matches!(source, "IN" | "OUT" | "FWD") {
        let direction = source;
        source = fields.next()?;
        Some(direction.into())
    } else {
        None
    };
    let (port, protocol) = match target.split_once('/') {
        Some((port, proto @ ("tcp" | "udp"))) => (port, Some(proto.into())),
        _ => (target, None),
    };
    Some(FirewallRule {
        id: id.into(),
        action: action.into(),
        direction,
        protocol,
        port: Some(port.into()),
        source: Some(source.into()),
        raw: raw.into(),
        ..Default::default()
    })
}

pub(crate) fn parse_ufw(verbose: &str, numbered: &str) -> Option<(bool, Vec<FirewallRule>)> {
    let status = verbose
        .lines()
        .chain(numbered.lines())
        .find_map(|line| line.trim().strip_prefix("Status:"))?;
    match status.trim() {
        "inactive" => Some((false, Vec::new())),
        "active" => {
            let mut rules: Vec<_> = numbered.lines().filter_map(parse_rule).collect();
            if rules.is_empty() {
                rules.extend(verbose.lines().filter_map(parse_rule));
            }
            Some((true, rules))
        }
        _ => None,
    }
}

pub(super) fn args(operation: Operation<'_>) -> Result<Vec<String>, RuleError> {
    match operation {
        Operation::Service(action) => Ok(vec!["--force".into(), action.into()]),
        Operation::Delete(id) if valid_id(id) => {
            Ok(vec!["--force".into(), "delete".into(), id.into()])
        }
        Operation::Delete(_) => Err(RuleError::Invalid),
        Operation::Add {
            action,
            port,
            protocol,
            source,
        } => {
            let mut args = vec![action.into()];
            if let Some(source) = source {
                args.extend(["from", source, "to", "any", "port", port].map(str::to_owned));
                if protocol != "any" {
                    args.extend(["proto", protocol].map(str::to_owned));
                }
            } else if protocol == "any" {
                args.push(port.into());
            } else {
                args.push(format!("{port}/{protocol}"));
            }
            Ok(args)
        }
    }
}
