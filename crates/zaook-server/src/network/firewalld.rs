//! firewalld 区域的列表解析和永久规则命令。
use std::{collections::HashSet, path::Path};

use super::rules::{
    CommandSpec, FirewallRule, Operation, RuleError, ScopedOperation, rule_words, valid_ports,
    valid_source, valid_zone,
};

pub(super) fn parse_zones(output: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    output
        .split_whitespace()
        .filter(|&name| valid_zone(name) && seen.insert(name))
        .map(str::to_owned)
        .collect()
}

fn rich_rule(raw: &str) -> FirewallRule {
    let mut rule = FirewallRule {
        id: format!("rich:{raw}"),
        raw: raw.into(),
        ..Default::default()
    };
    let mut action = "allow";
    let mut previous = "";
    for word in rule_words(raw) {
        match word {
            "accept" => action = "allow",
            "reject" => action = "reject",
            "drop" => action = "deny",
            _ => {
                if let Some((key, value)) = word.split_once('=') {
                    let value = value.trim_matches('"');
                    match (previous, key) {
                        ("source", "address") => rule.source = Some(value.into()),
                        ("port", "port") => rule.port = Some(value.into()),
                        (_, "protocol") => rule.protocol = Some(value.into()),
                        _ => {}
                    }
                }
            }
        }
        previous = word;
    }
    rule.action = action.into();
    rule
}

pub(crate) fn parse_firewalld(output: &str) -> Vec<FirewallRule> {
    let mut rules = Vec::new();
    let mut rich = false;
    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // rich rule 可能用制表符缩进，IPv6 地址中的冒号不是字段分隔符。
        let header = line
            .split_once(':')
            .filter(|(name, _)| !name.contains(['=', '"']));
        if rich && raw.starts_with(char::is_whitespace) && header.is_none() {
            rules.push(rich_rule(line));
            continue;
        }
        rich = false;
        let Some((field, values)) = header else {
            continue;
        };
        let kind = match field {
            "ports" => "port",
            "services" => "service",
            "sources" => "source",
            "rich rules" => {
                rich = true;
                if values.trim().starts_with("rule ") {
                    rules.push(rich_rule(values.trim()));
                }
                continue;
            }
            _ => continue,
        };
        for item in values
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
        {
            let mut rule = FirewallRule {
                id: format!("{kind}:{item}"),
                action: "allow".into(),
                ..Default::default()
            };
            if kind == "port" {
                let Some((port, protocol)) = item.split_once('/') else {
                    continue;
                };
                rule.port = Some(port.into());
                rule.protocol = Some(protocol.into());
                rule.raw = item.into();
            } else {
                rule.raw = format!("{kind} {item}");
                if kind == "source" {
                    rule.source = Some(item.into());
                }
            }
            rules.push(rule);
        }
    }
    rules
}

fn valid_port_id(value: &str) -> bool {
    value.len() <= 64
        && value.split_once('/').is_some_and(|(port, protocol)| {
            !protocol.is_empty()
                && protocol.bytes().all(|b| b.is_ascii_lowercase())
                && (valid_ports(port, '-') || valid_ports(port, ':'))
        })
}

fn remove_arg(id: &str) -> Result<String, RuleError> {
    let (kind, value) = id.split_once(':').ok_or(RuleError::Invalid)?;
    if value.trim().is_empty() {
        return Err(RuleError::Invalid);
    }
    let option = match kind {
        "port" if valid_port_id(value) => "port",
        "service"
            if value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
        {
            "service"
        }
        "source" if valid_source(value) => "source",
        "rich" if value.len() <= 512 && !value.contains(['\n', '\r', '\0']) => "rich-rule",
        _ => return Err(RuleError::Invalid),
    };
    Ok(format!("--remove-{option}={value}"))
}

pub(super) fn commands<'a>(
    bin: &'a Path,
    operation: ScopedOperation<'_>,
) -> Result<Vec<CommandSpec<'a>>, RuleError> {
    let mut commands = Vec::new();
    let mut permanent = |zone: Option<&str>, arg: String| {
        let args = match zone {
            Some(name) => vec!["--permanent".into(), format!("--zone={name}"), arg],
            None => vec!["--permanent".into(), arg],
        };
        commands.push((bin, args));
    };
    match operation {
        ScopedOperation::Rule {
            operation: Operation::Service(action),
            ..
        } => {
            return Ok(vec![(
                Path::new("/usr/bin/systemctl"),
                vec![action.into(), "--now".into(), "firewalld".into()],
            )]);
        }
        ScopedOperation::AddService { service, zone } => {
            permanent(zone, format!("--add-service={service}"));
        }
        ScopedOperation::Rule {
            operation: Operation::Delete(id),
            zone,
        } => {
            permanent(zone, remove_arg(id)?);
        }
        ScopedOperation::Rule {
            operation:
                Operation::Add {
                    action,
                    port,
                    protocol,
                    source,
                },
            zone,
        } => {
            let ports = port.replace(':', "-");
            if action == "allow" && source.is_none() && protocol != "any" && !ports.contains(',') {
                permanent(zone, format!("--add-port={ports}/{protocol}"));
            } else {
                let verdict = match action {
                    "allow" => "accept",
                    "deny" => "drop",
                    _ => "reject",
                };
                let family = if source.is_some_and(|s| s.contains(':')) {
                    "ipv6"
                } else {
                    "ipv4"
                };
                let source =
                    source.map_or_else(String::new, |s| format!(" source address=\"{s}\""));
                let protocol = if protocol == "any" {
                    String::new()
                } else {
                    format!(" protocol=\"{protocol}\"")
                };
                for port in ports.split(',') {
                    permanent(
                        zone,
                        format!(
                            "--add-rich-rule=rule family=\"{family}\"{source} port port=\"{port}\"{protocol} {verdict}"
                        ),
                    );
                }
            }
        }
    }
    commands.push((bin, vec!["--reload".into()]));
    Ok(commands)
}
