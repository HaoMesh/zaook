//! Match public, canonical write arguments in the tool declaration's order.
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

use super::ToolSpec;
use crate::{error::AppError, hub_common::bad};

#[derive(Serialize)]
pub(crate) struct Rule {
    id: i64,
    name: String,
    kind: String,
    pattern: String,
    action: String,
    enabled: bool,
    created_at: i64,
    #[serde(skip)]
    prefix: Vec<String>,
}

pub(crate) fn load_rules(conn: &Connection, user_id: i64) -> Result<Vec<Rule>, AppError> {
    let mut stmt = conn.prepare("SELECT id,name,kind,pattern,action,enabled,created_at FROM tool_intercept_rules WHERE user_id=?1 ORDER BY id DESC")?;
    let mut rows = stmt.query([user_id])?;
    let mut rules = Vec::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(2)?;
        let pattern: String = row.get(3)?;
        let prefix = if kind == "argv_prefix" {
            serde_json::from_str(&pattern)
                .map_err(|_| bad("tool_gate_invalid", "无法读取拦截规则"))?
        } else {
            Vec::new()
        };
        rules.push(Rule {
            id: row.get(0)?,
            name: row.get(1)?,
            kind,
            pattern,
            action: row.get(4)?,
            enabled: row.get(5)?,
            created_at: row.get(6)?,
            prefix,
        });
    }
    Ok(rules)
}

pub(crate) fn revision(conn: &Connection, user_id: i64) -> Result<i64, AppError> {
    Ok(conn
        .query_row(
            "SELECT revision FROM tool_gate_revisions WHERE user_id=?1",
            [user_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

#[derive(Debug)]
pub(crate) struct GateDecision {
    pub decision: &'static str,
    pub decided_by: &'static str,
    pub rule_id: Option<i64>,
    pub detail: String,
}

impl GateDecision {
    pub(crate) fn system_deny(detail: impl Into<String>) -> Self {
        Self {
            decision: "deny",
            decided_by: "system",
            rule_id: None,
            detail: detail.into(),
        }
    }

    pub(crate) fn human(approved: bool, rule_id: Option<i64>) -> Self {
        Self {
            decision: if approved { "allow" } else { "deny" },
            decided_by: "human",
            rule_id,
            detail: if approved {
                "人工批准"
            } else {
                "人工驳回"
            }
            .into(),
        }
    }
}

/// The caller supplies the authorized tool definition and the owner's rules.
/// Never flatten fields, skip empty positions, or include private binding data.
pub(crate) fn evaluate(
    access: &ToolSpec,
    rules: &[Rule],
    tool_id: &str,
    params: &Value,
) -> GateDecision {
    if access.id != tool_id
        || !matches!(access.classification.as_str(), "write" | "sensitive_write")
    {
        return GateDecision::system_deny("无效的写入工具");
    }
    let matches = |rule: &Rule| {
        if rule.kind == "tool" {
            return rule.pattern == tool_id;
        }
        let Some((first, args)) = rule.prefix.split_first() else {
            return false;
        };
        first == tool_id
            && args.len() <= access.parameters.len()
            && args.iter().zip(&access.parameters).all(|(token, p)| {
                params.get(&p.name).and_then(Value::as_str) == Some(token.as_str())
            })
    };
    for action in ["deny", "ask"] {
        if let Some(rule) = rules
            .iter()
            .find(|r| r.enabled && r.action == action && matches(r))
        {
            return GateDecision {
                decision: action,
                decided_by: "rule",
                rule_id: Some(rule.id),
                detail: if action == "deny" {
                    format!("tool_gate_denied：命中拦截规则「{}」", rule.name)
                } else {
                    format!("规则「{}」要求逐次审批", rule.name)
                },
            };
        }
    }
    let (decision, detail) = match access.approval.as_str() {
        "always" => ("ask", "工具要求逐次审批"),
        "never" => ("allow", "工具允许直接执行"),
        _ => return GateDecision::system_deny("未知审批策略"),
    };
    GateDecision {
        decision,
        decided_by: "system",
        rule_id: None,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tooling::{find, plan_write};
    use serde_json::json;

    fn prefix(tokens: &[&str]) -> Rule {
        Rule {
            id: 2,
            name: "保护目标".into(),
            kind: "argv_prefix".into(),
            pattern: serde_json::to_string(tokens).unwrap(),
            action: "deny".into(),
            enabled: true,
            created_at: 0,
            prefix: tokens.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn prefix_matches_whole_ordered_public_tokens_only() {
        let id = "backup.create";
        let spec = find(id).unwrap();
        let plan = plan_write(
            id,
            &json!({"name":"daily","target_id":"42","kind":"website"}),
        )
        .unwrap();
        let matches = |tokens: &[&str]| {
            evaluate(&spec, &[prefix(tokens)], id, &plan.params).decision == "deny"
        };
        assert!(matches(&[id]));
        assert!(matches(&[id, "website", "42"]));
        assert!(matches(&[id, "website", "42", "daily"]));
        assert!(!matches(&["backup", "website"]));
        assert!(!matches(&[id, "website", "4"]));
        assert!(!matches(&[id, "42", "website"]));
        assert!(!matches(&[id, "website", "daily"]));
        assert!(!matches(&[id, "website", "42", "daily", "extra"]));
        let id = "room.handoff";
        let mut plan = plan_write(
            id,
            &json!({"content":" x y ","member_id":"02","room_id":" 001 "}),
        )
        .unwrap();
        plan.params["_binding"] = json!("private");
        let check = |tokens: &[&str]| {
            evaluate(&find(id).unwrap(), &[prefix(tokens)], id, &plan.params).decision
        };
        assert_eq!(check(&[id, "1", "2", "x y"]), "deny");
        assert_eq!(check(&[id, "1", "2", "x", "y"]), "ask");
        assert_eq!(check(&[id, "1", "2", "x y", "private"]), "ask");
    }

    #[test]
    fn deny_beats_ask_and_ask_overrides_automatic_policy() {
        let id = "service.restart";
        let mut spec = find(id).unwrap();
        spec.approval = "never".into();
        let params = json!({"unit":"nginx.service"});
        let mut rules = [
            Rule {
                id: 1,
                kind: "tool".into(),
                pattern: id.into(),
                action: "ask".into(),
                ..prefix(&[])
            },
            prefix(&[id, "nginx.service"]),
        ];
        let check = |rules: &[Rule]| evaluate(&spec, rules, id, &params);
        assert_eq!(check(&[]).decision, "allow");
        assert_eq!(check(&rules).rule_id, Some(2));
        rules.reverse();
        assert_eq!(check(&rules).decision, "deny");
        rules[0].enabled = false;
        let gate = check(&rules);
        assert_eq!(
            (gate.decision, gate.decided_by, gate.rule_id),
            ("ask", "rule", Some(1))
        );
    }
}
