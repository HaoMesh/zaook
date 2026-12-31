//! 工具清单与写入计划的纯逻辑单元测试。

use serde_json::json;

use super::*;

fn allow_all(_: &str) -> bool {
    true
}

fn deny_all(_: &str) -> bool {
    false
}

#[test]
fn catalog_has_unique_ids_and_stable_grouped_order() {
    let items = catalog();
    assert_eq!(items.len(), 14);
    let mut ids = std::collections::HashSet::new();
    for spec in &items {
        assert!(ids.insert(spec.id.as_str()), "重复工具：{}", spec.id);
        assert!(!spec.title.is_empty());
        assert!(!spec.description.is_empty());
        assert!(CONNECTORS.iter().any(|&(id, ..)| id == spec.connector));
        match spec.classification.as_str() {
            "read" => {
                assert_eq!(spec.approval, "never");
                assert!(spec.parameters.is_empty());
            }
            "write" | "sensitive_write" => assert_eq!(spec.approval, "always"),
            other => panic!("未知分类：{other}"),
        }
    }
    let order: Vec<&str> = items.iter().map(|s| s.id.as_str()).collect();
    let catalog_again = catalog();
    let repeat: Vec<&str> = catalog_again.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(order, repeat);
    assert_eq!(
        CONNECTORS.len(),
        CONNECTOR_TOOLS.len(),
        "每个连接器都应声明工具列表"
    );
    for entry in CONNECTOR_TOOLS {
        let listed: Vec<&str> = items
            .iter()
            .filter(|s| s.connector == entry.0)
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(
            listed.as_slice(),
            entry.1,
            "连接器 {} 的工具顺序应固定",
            entry.0
        );
    }
    assert_eq!(
        find("service.restart").unwrap().classification,
        "sensitive_write"
    );
    assert_eq!(find("backup.create").unwrap().classification, "write");
    assert!(find("nonexistent.tool").is_none());
    for &(id, _, permission) in crate::health_center::CHECKS {
        let spec = find(id).unwrap();
        assert_eq!(spec.permission, permission);
        assert_eq!(spec.classification, "read");
        assert_eq!(spec.approval, "never");
    }
}

#[test]
fn skills_default_tools_all_exist_in_catalog() {
    let catalog = catalog();
    let known: std::collections::HashSet<&str> = catalog.iter().map(|s| s.id.as_str()).collect();
    let skills = skills();
    assert_eq!(skills.len(), 6);
    let mut ids = std::collections::HashSet::new();
    for skill in &skills {
        assert!(ids.insert(skill.id.as_str()));
        assert!(!skill.default_tools.is_empty());
        for tool in &skill.default_tools {
            assert!(
                known.contains(tool.as_str()),
                "技能 {} 含未知工具 {tool}",
                skill.id
            );
            let spec = find(tool).unwrap();
            assert_eq!(spec.classification, "read");
        }
    }
    assert!(ids.contains("full_inspection"));
    assert!(ids.contains("certificate_review"));
}

#[test]
fn read_authorization_denies_missing_permission_and_write_tools() {
    let read = find("system.health.read").unwrap();
    let err = authorize_read(&read, deny_all).unwrap_err();
    assert_eq!(err.status(), StatusCode::FORBIDDEN);
    assert_eq!(err.code(), "tool_forbidden");
    assert!(authorize_read(&read, allow_all).is_ok());

    let write = find("service.restart").unwrap();
    let err = authorize_read(&write, allow_all).unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert_eq!(err.code(), "invalid_tool");
    assert!(authorize_write(&read, allow_all).is_err());
    assert!(authorize_write(&write, allow_all).is_ok());

    let err = authorize_write(&write, deny_all).unwrap_err();
    assert_eq!(err.code(), "tool_forbidden");
}

#[test]
fn tool_availability_respects_permission_and_module_gate() {
    let mail = find("mail.summary").unwrap();
    assert!(tool_available(&mail, allow_all, true));
    assert!(!tool_available(&mail, allow_all, false));
    assert!(!tool_available(&mail, deny_all, true));
    let health = find("system.health.read").unwrap();
    assert!(tool_available(&health, allow_all, false));
}

#[test]
fn plan_write_validates_params_and_canonicalizes() {
    let plan = plan_write(
        "backup.create",
        &json!({"name": "daily", "kind": "system", "target_id": ""}),
    )
    .unwrap();
    assert_eq!(plan.classification, "write");
    assert_eq!(plan.summary, "创建 system 备份（daily）");
    assert_eq!(plan.resource, "backup:system:default");
    assert_eq!(
        plan.params,
        json!({"kind": "system", "name": "daily", "target_id": ""})
    );
    let encoded = serde_json::to_string(&plan.params).unwrap();
    assert_eq!(
        encoded,
        "{\"kind\":\"system\",\"name\":\"daily\",\"target_id\":\"\"}"
    );

    let defaults = plan_write(
        "backup.create",
        &json!({"kind": "website", "target_id": "7"}),
    )
    .unwrap();
    assert_eq!(defaults.summary, "创建 website 备份（目标 7）");
    assert_eq!(defaults.resource, "backup:website:7");
    assert_eq!(defaults.params["name"], "");

    let restart = plan_write("service.restart", &json!({"unit": "nginx.service"})).unwrap();
    assert_eq!(restart.classification, "sensitive_write");
    assert_eq!(restart.summary, "重启服务 nginx.service");
    assert_eq!(restart.resource, "unit:nginx.service");
    assert_eq!(restart.params, json!({"unit": "nginx.service"}));
}

#[test]
fn plan_write_rejects_invalid_inputs() {
    let cases: Vec<(&str, serde_json::Value)> = vec![
        ("service.restart", json!({})),
        ("service.restart", json!({"unit": ""})),
        ("service.restart", json!({"unit": "nginx"})),
        ("service.restart", json!({"unit": "-bad.service"})),
        (
            "service.restart",
            json!({"unit": "nginx.service", "extra": "x"}),
        ),
        ("backup.create", json!({})),
        ("backup.create", json!({"kind": "unknown"})),
        (
            "backup.create",
            json!({"kind": "system", "name": ".hidden"}),
        ),
        ("backup.create", json!({"kind": "system", "name": "a..b"})),
        (
            "backup.create",
            json!({"kind": "system", "name": "bad name"}),
        ),
        (
            "backup.create",
            json!({"kind": "system", "name": "x".repeat(81)}),
        ),
        (
            "backup.create",
            json!({"kind": "system", "target_id": "a\nb"}),
        ),
        (
            "backup.create",
            json!({"kind": "system", "target_id": "x".repeat(129)}),
        ),
        (
            "backup.create",
            json!({"kind": "system", "unit": "a.service"}),
        ),
    ];
    for (tool, params) in cases {
        assert!(
            plan_write(tool, &params).is_err(),
            "应拒绝 {tool} 的参数 {params}"
        );
    }
    assert!(plan_write("service.restart", &json!([])).is_err());
    assert!(plan_write("system.health.read", &json!({})).is_err());
    assert!(plan_write("not.a.tool", &json!({})).is_err());
    let err = plan_write("service.restart", &json!({})).unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert!(err.to_string().contains("unit"));
}

#[test]
fn text_helpers_bound_and_sanitize_evidence() {
    assert_eq!(truncate("abcdef", 3), "ab…");
    assert_eq!(truncate("abc", 3), "abc");
    assert_eq!(sanitize("a\nb\rc"), "a b c");
    assert_eq!(worst_health(&["ok", "warning", "ok"]), "warning");
    assert_eq!(worst_health(&["critical", "warning"]), "critical");
    assert_eq!(worst_health(&["ok", "unknown"]), "unknown");
    assert_eq!(worst_health(&["ok"]), "ok");
    let out = outcome(
        "succeeded",
        format!("标题：状态｜{}", "x".repeat(400)),
        vec!["y".repeat(500)],
        "ok",
    );
    assert!(out.summary.chars().count() <= 600);
    assert_eq!(out.evidence.len(), 1);
    assert_eq!(out.evidence[0].chars().count(), 300);
    assert_eq!(out.alert.as_deref(), Some("ok"));
}
