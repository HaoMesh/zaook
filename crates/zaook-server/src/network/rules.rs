//! 各后端共用的规则视图、写请求校验和命令分派。
use std::{net::IpAddr, path::Path};

use serde::{Deserialize, Serialize};

use super::{firewall::Firewall, firewalld, ufw};

#[derive(Default, Serialize)]
pub(crate) struct FirewallRule {
    pub id: String,
    pub action: String,
    pub direction: Option<String>,
    pub protocol: Option<String>,
    pub port: Option<String>,
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    pub raw: String,
}

// 不把引号内的日志前缀、注释或 nft 匿名集合拆成多个字段。
pub(super) fn rule_words(line: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    let mut in_set = false;
    line.split(move |c: char| {
        if escaped {
            escaped = false;
        } else {
            match c {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '{' if !quoted => in_set = true,
                '}' if !quoted => in_set = false,
                _ => return !quoted && !in_set && c.is_ascii_whitespace(),
            }
        }
        false
    })
    .filter(|word| !word.is_empty())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuleRequest {
    pub action: String,
    pub port: Option<String>,
    pub protocol: Option<String>,
    pub source: Option<String>,
    pub id: Option<String>,
    pub zone: Option<String>,
    pub service: Option<String>,
    pub confirm: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RuleError {
    Confirmation,
    Unsupported,
    Invalid,
}

pub(super) type CommandSpec<'a> = (&'a Path, Vec<String>);

pub(super) enum Operation<'a> {
    Add {
        action: &'a str,
        port: &'a str,
        protocol: &'a str,
        source: Option<&'a str>,
    },
    Delete(&'a str),
    Service(&'a str),
}

// UFW 只处理原有的通用操作，不接受区域或 firewalld 服务。
pub(super) enum ScopedOperation<'a> {
    Rule {
        operation: Operation<'a>,
        zone: Option<&'a str>,
    },
    AddService {
        service: &'a str,
        zone: Option<&'a str>,
    },
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn valid_zone(zone: &str) -> bool {
    valid_name(zone)
}

pub(super) fn valid_service(service: &str) -> bool {
    valid_name(service)
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn port_number(s: &str) -> Option<u16> {
    if !digits(s) {
        return None;
    }
    s.parse().ok().filter(|&n| n > 0)
}

pub(crate) fn valid_ports(ports: &str, separator: char) -> bool {
    ports
        .split(',')
        .all(|part| match part.split_once(separator) {
            Some((start, end)) => matches!(
                (port_number(start), port_number(end)),
                (Some(a), Some(b)) if a <= b
            ),
            None => port_number(part).is_some(),
        })
}

pub(crate) fn valid_source(source: &str) -> bool {
    if source.len() > 64
        || !source
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'/'))
    {
        return false;
    }
    let (addr, prefix) = match source.split_once('/') {
        Some((addr, prefix)) => (addr, Some(prefix)),
        None => (source, None),
    };
    let Ok(ip) = addr.parse::<IpAddr>() else {
        return false;
    };
    let max = if ip.is_ipv4() { 32 } else { 128 };
    prefix.is_none_or(|s| digits(s) && s.parse::<u8>().is_ok_and(|n| n <= max))
}

impl RuleRequest {
    pub fn action(&self) -> &str {
        match self.action.as_str() {
            "allow" | "deny" | "reject" | "add-service" | "delete" | "enable" | "disable" => {
                &self.action
            }
            _ => "invalid",
        }
    }

    fn operation(&self) -> Result<ScopedOperation<'_>, RuleError> {
        let action = self.action();
        let zone = self.zone.as_deref();
        if zone.is_some_and(|name| !valid_zone(name)) {
            return Err(RuleError::Invalid);
        }
        let operation = match action {
            "allow" | "deny" | "reject" if self.service.is_none() => {
                let port = self
                    .port
                    .as_deref()
                    .filter(|s| valid_ports(s, ':'))
                    .ok_or(RuleError::Invalid)?;
                let protocol = self.protocol.as_deref().unwrap_or("tcp");
                let source = self.source.as_deref();
                if !matches!(protocol, "tcp" | "udp" | "any")
                    || self.id.is_some()
                    || source.is_some_and(|s| !valid_source(s))
                {
                    return Err(RuleError::Invalid);
                }
                Operation::Add {
                    action,
                    port,
                    protocol,
                    source,
                }
            }
            "add-service" | "delete" | "enable" | "disable" => {
                if self.port.is_some() || self.protocol.is_some() || self.source.is_some() {
                    return Err(RuleError::Invalid);
                }
                match (action, self.id.as_deref(), self.service.as_deref()) {
                    ("add-service", None, Some(service)) if valid_service(service) => {
                        return Ok(ScopedOperation::AddService { service, zone });
                    }
                    ("delete", Some(id), None) => Operation::Delete(id),
                    ("enable" | "disable", None, None) if zone.is_none() => {
                        Operation::Service(action)
                    }
                    _ => return Err(RuleError::Invalid),
                }
            }
            _ => return Err(RuleError::Invalid),
        };
        Ok(ScopedOperation::Rule { operation, zone })
    }

    pub fn commands<'a>(&self, tool: &'a Firewall) -> Result<Vec<CommandSpec<'a>>, RuleError> {
        if self.confirm != Some(true) {
            return Err(RuleError::Confirmation);
        }
        match tool {
            Firewall::Ufw(_) if self.zone.is_some() => Err(RuleError::Invalid),
            Firewall::Ufw(bin) => match self.operation()? {
                ScopedOperation::Rule { operation, .. } => Ok(vec![(bin, ufw::args(operation)?)]),
                ScopedOperation::AddService { .. } => Err(RuleError::Unsupported),
            },
            Firewall::Firewalld(bin) => firewalld::commands(bin, self.operation()?),
            _ => Err(RuleError::Unsupported),
        }
    }
}
