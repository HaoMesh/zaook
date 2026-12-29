//! 解析 nft [-a] list ruleset 的逐行输出，不执行命令。
use super::rules::{FirewallRule, rule_words};

fn split_handle(line: &str) -> (&str, &str) {
    if let Some((body, comment)) = line.rsplit_once('#') {
        let mut words = comment.split_ascii_whitespace();
        if let (Some("handle"), Some(id), None) = (words.next(), words.next(), words.next())
            && id.bytes().all(|b| b.is_ascii_digit())
        {
            return (body.trim_end(), id);
        }
    }
    (line, "")
}

fn parse_rule(raw: &str, id: &str, table: &str, chain: &str) -> FirewallRule {
    let mut rule = FirewallRule {
        id: id.into(),
        raw: raw.into(),
        table: Some(table.into()),
        chain: Some(chain.into()),
        ..Default::default()
    };
    let mut words = rule_words(raw.trim_end_matches(';')).peekable();
    while let Some(word) = words.next() {
        match word {
            "iif" | "iifname" => rule.direction = Some("in".into()),
            "oif" | "oifname" if rule.direction.is_none() => rule.direction = Some("out".into()),
            "l4proto" | "protocol" | "nexthdr" => {
                rule.protocol = words.next().map(str::to_ascii_lowercase);
            }
            "tcp" | "udp" | "sctp" | "dccp" | "udplite" | "icmp" | "icmpv6"
                if matches!(
                    words.peek().copied(),
                    Some("dport" | "sport" | "type" | "flags")
                ) =>
            {
                rule.protocol = Some(word.into());
            }
            "dport" => {
                rule.port = words.next().map(|port| {
                    port.trim_matches(['{', '}'])
                        .split_ascii_whitespace()
                        .collect()
                });
            }
            "saddr" => rule.source = words.next().map(str::to_owned),
            "jump" | "goto" => {
                if let Some(target) = words.next() {
                    rule.action = format!("{word} {}", target.to_ascii_lowercase());
                }
                break;
            }
            "accept" | "drop" | "reject" | "return" | "continue" | "queue" | "masquerade"
            | "dnat" | "snat" | "redirect" => {
                rule.action = word.into();
                break;
            }
            "comment" | "#" => break,
            _ => {}
        }
    }
    if rule.action.is_empty() {
        rule.action = "rule".into();
    }
    rule
}

pub(super) fn parse_nft(raw: &str) -> Vec<FirewallRule> {
    let mut rules = Vec::new();
    let mut table = None;
    let mut chain = None;
    let mut depth = 0usize;
    for line in raw.lines() {
        let (body, id) = split_handle(line.trim());
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        if let Some(header) = body.strip_suffix('{') {
            let mut fields = header.split_ascii_whitespace();
            match (depth, fields.next()) {
                (0, Some("table")) => table = fields.next_back(),
                (1, Some("chain")) => chain = fields.next(),
                _ => {}
            }
            depth += 1;
        } else if body.starts_with('}') {
            depth = depth.saturating_sub(1);
            if depth < 2 {
                chain = None;
            }
            if depth == 0 {
                table = None;
            }
        } else if let (2, Some(table), Some(chain)) = (depth, table, chain)
            && !matches!(
                body.split_ascii_whitespace().next(),
                Some("type" | "policy" | "comment" | "flags")
            )
        {
            rules.push(parse_rule(body, id, table, chain));
        }
    }
    rules
}
