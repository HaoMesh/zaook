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
    let mut ids = std::collections::HashSet::new();
    for spec in &items {
        assert!(ids.insert(spec.id.as_str()), "重复工具：{}", spec.id);
        assert!(!spec.title.is_empty());
        assert!(!spec.description.is_empty());
        assert!(CONNECTORS.iter().any(|&(id, ..)| id == spec.connector));
        match spec.classification.as_str() {
            "read" => {
                assert_eq!(spec.approval, "never");
                assert!(spec.parameters.iter().all(|p| !p.name.is_empty()));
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
    let remote = find("remote_servers.read").unwrap();
    assert_eq!(remote.connector, "zaook_ops");
    assert_eq!(remote.permission, "servers.read");
    assert!(
        order
            .windows(3)
            .any(|ids| ids == ["processes.list", "remote_servers.read", "service.logs.read"])
    );
    assert!(find("nonexistent.tool").is_none());
    for &(id, _, permission) in crate::health_center::CHECKS {
        assert!(ids.contains(id), "检查未加入连接器：{id}");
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
    for (id, module) in [
        ("mail.summary", "mail"),
        ("mail.send", "mail"),
        ("certificate.renew", "certificate"),
        ("app.restart", "settings"),
        ("website.health.read", "website"),
        ("docker.usage.read", "docker"),
        ("firewall.status.read", "firewall"),
        ("ssh.status.read", "ssh"),
        ("room.merge.preview", "agents"),
        ("rooms.list", "agents"),
        ("room.message.send", "agents"),
        ("room.handoff", "agents"),
        ("room.merge.approve", "agents"),
    ] {
        let spec = find(id).unwrap();
        assert_eq!(module_gate(&spec.id), Some(module));
        assert!(!permitted(&spec, deny_all));
        assert!(permitted(&spec, allow_all));
        if id.starts_with("room.") {
            assert!(!permitted(&spec, |p| p != "agents.read"));
        }
    }
    let merge = find("room.merge.approve").unwrap();
    assert!(authorize_write(&merge, |p| p == "agents.read").is_err());
    assert!(authorize_write(&merge, |p| p == "agents.merge").is_err());
}

#[test]
fn extension_writes_cannot_be_read_or_run_with_unexpected_arguments() {
    for id in [
        "certificate.renew",
        "app.restart",
        "mail.send",
        "room.message.send",
        "room.handoff",
        "room.merge.approve",
    ] {
        let spec = find(id).unwrap();
        assert!(authorize_read(&spec, allow_all).is_err());
        assert!(authorize_write(&spec, deny_all).is_err());
        assert!(authorize_write(&spec, allow_all).is_ok());
        assert!(plan_write(id, &json!({"unexpected": true})).is_err());
        assert!(plan_write(id, &json!([])).is_err());
    }
    let preview = find("room.merge.preview").unwrap();
    assert!(authorize_read(&preview, allow_all).is_ok());
    assert!(plan_write(&preview.id, &json!({})).is_err());
    let mut write = find("service.restart").unwrap();
    write.approval = "never".into();
    assert!(authorize_write(&write, allow_all).is_err());
    assert!(plan_for(&write, &json!({"unit":"nginx.service"})).is_err());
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
        ("service.restart", json!({"unit": "nginx.socket"})),
        ("service.restart", json!({"unit": "nginx.timer"})),
        ("service.restart", json!({"unit": "worker@.service"})),
        ("service.restart", json!({"unit": ".service"})),
        (
            "service.restart",
            json!({"unit": "nginx.service", "port": "22"}),
        ),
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

#[test]
fn process_detail_requires_valid_pid_and_rejects_unknown_keys() {
    let spec = find("process.detail.read").unwrap();
    assert_eq!(spec.classification, "read");
    assert_eq!(spec.approval, "never");
    assert_eq!(spec.permission, "ops.read");
    assert_eq!(
        validate_read_params(&spec, &json!({}))
            .unwrap_err()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(validate_read_params(&spec, &json!({"pid": ""})).is_err());
    assert!(validate_read_params(&spec, &json!({"pid": "abc"})).is_err());
    assert!(validate_read_params(&spec, &json!({"pid": "1.5"})).is_err());
    assert!(validate_read_params(&spec, &json!({"pid": "-1"})).is_err());
    assert!(validate_read_params(&spec, &json!({"pid": "1", "unit": "x"})).is_err());
    assert!(validate_read_params(&spec, &json!(["1"])).is_err());
    assert_eq!(
        validate_read_params(&spec, &json!({"pid": " 42 "})).unwrap(),
        json!({"pid": "42"})
    );
    assert_eq!(
        validate_read_params(&spec, &json!({"pid": 7})).unwrap(),
        json!({"pid": "7"})
    );
    let plain = find("processes.list").unwrap();
    assert!(validate_read_params(&plain, &json!({})).is_ok());
    assert!(validate_read_params(&plain, &json!(null)).is_ok());
    assert!(validate_read_params(&plain, &json!({"pid": "1"})).is_err());
}

#[test]
fn proc_stat_parser_handles_spaces_and_parentheses_in_comm() {
    let raw = "1234 (my (odd) proc) S 1 2 3 4 5 6 7 8 9 10 150 25 0 0 20 0 4 0 999 4096000 512 18446744073709551615";
    let stat = parse_proc_stat(raw).unwrap();
    assert_eq!(stat.comm, "my (odd) proc");
    assert_eq!(stat.state, "S");
    assert_eq!(stat.ppid, 1);
    assert_eq!(stat.utime, 150);
    assert_eq!(stat.stime, 25);
    assert_eq!(stat.threads, 4);
    assert_eq!(stat.vsize, 4096000);
    assert_eq!(stat.rss_pages, 512);
    assert!(parse_proc_stat("garbage").is_none());
    assert!(parse_proc_stat("1 (short) S 1 2 3").is_none());
    assert!(
        parse_proc_stat("x (comm) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20").is_none()
    );
}

#[test]
fn process_detail_reads_live_process_and_reports_missing_pid() {
    let pid = std::process::id();
    let out = process_detail(&json!({"pid": pid.to_string()}));
    assert_eq!(out.status, "succeeded", "{}", out.summary);
    assert_eq!(out.alert.as_deref(), Some("ok"));
    assert!(
        out.evidence
            .iter()
            .any(|line| line.contains(&format!("PID：{pid}")))
    );
    assert!(out.summary.contains(&format!("进程 {pid}")));
    let missing = process_detail(&json!({"pid": u32::MAX.to_string()}));
    assert_eq!(missing.status, "failed");
    assert!(missing.summary.contains("不存在"));
    let invalid = process_detail(&json!({}));
    assert_eq!(invalid.status, "failed");
}
