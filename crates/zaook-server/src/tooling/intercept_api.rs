//! 个人工具拦截规则及门禁决策历史。规则可包含私有参数，审计只记录规则编号和策略。
use axum::{
    Json, Router,
    extract::{
        Path, Query,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    routing::{get, put},
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::intercept::{Rule, load_rules};
use crate::{
    api::{ApiResponse, AppState, json_body},
    error::AppError,
    hub::Access,
    hub_common::{bad, clean_text, encode, not_found, now_unix, parse_id},
};

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;
type Payload = Result<Json<RuleInput>, JsonRejection>;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/tooling/intercept-rules",
            get(list_rules).post(create_rule),
        )
        .route(
            "/tooling/intercept-rules/{id}",
            put(update_rule).delete(delete_rule),
        )
        .route("/tooling/gate-decisions", get(list_decisions))
}

#[derive(Serialize)]
struct RuleList {
    items: Vec<Rule>,
    can_manage: bool,
}

async fn list_rules(access: Access) -> Reply<RuleList> {
    let user_id = access.user_id;
    let items = access
        .state
        .db
        .with_conn(move |conn| load_rules(conn, user_id))
        .await?;
    Ok(Json(ApiResponse {
        data: RuleList {
            items,
            can_manage: access.allows("bots.manage"),
        },
    }))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Prefix {
    Text(String),
    Tokens(Vec<String>),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RuleInput {
    Tool {
        name: String,
        pattern: String,
        action: String,
        enabled: bool,
    },
    ArgvPrefix {
        name: String,
        pattern: Prefix,
        action: String,
        enabled: bool,
    },
}

fn validate_tool(id: &str) -> Result<(), AppError> {
    if !super::find(id)
        .is_some_and(|spec| matches!(spec.classification.as_str(), "write" | "sensitive_write"))
    {
        return Err(bad("invalid_tool", "拦截规则必须指定已注册的写入工具"));
    }
    Ok(())
}

fn canonical_prefix(prefix: Prefix) -> Result<String, AppError> {
    let tokens = match prefix {
        Prefix::Tokens(tokens) => tokens,
        Prefix::Text(raw) => serde_json::from_str(&raw)
            .map_err(|_| bad("invalid_pattern", "参数前缀必须是 JSON 字符串数组"))?,
    };
    if !(1..=8).contains(&tokens.len()) || tokens.iter().any(|token| token.trim().is_empty()) {
        return Err(bad("invalid_pattern", "参数前缀应包含 1 至 8 个非空字符串"));
    }
    validate_tool(&tokens[0])?;
    // 只规范 JSON 编码，保留参数的原始内容和位置。
    encode(&tokens)
}

fn map_rule_error(error: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(sqlite, _) = &error
        && sqlite.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    {
        return AppError::api(
            StatusCode::CONFLICT,
            "intercept_rule_exists",
            "已存在相同的拦截规则",
        );
    }
    error.into()
}

fn require_rule(changed: usize) -> Result<(), AppError> {
    if changed == 0 {
        return Err(not_found("intercept_rule_not_found", "拦截规则不存在"));
    }
    Ok(())
}

async fn create_rule(access: Access, payload: Payload) -> Reply {
    save_rule(access, None, json_body(payload)?).await
}

async fn update_rule(access: Access, Path(id): Path<String>, payload: Payload) -> Reply {
    save_rule(access, Some(parse_id(&id)?), json_body(payload)?).await
}

async fn save_rule(access: Access, id: Option<i64>, input: RuleInput) -> Reply {
    let (name, kind, pattern, action, enabled) = match input {
        RuleInput::Tool {
            name,
            pattern,
            action,
            enabled,
        } => {
            validate_tool(&pattern)?;
            (name, "tool", pattern, action, enabled)
        }
        RuleInput::ArgvPrefix {
            name,
            pattern,
            action,
            enabled,
        } => (
            name,
            "argv_prefix",
            canonical_prefix(pattern)?,
            action,
            enabled,
        ),
    };
    if name.chars().any(char::is_control) {
        return Err(bad("invalid_input", "规则名称不能包含控制字符"));
    }
    let name = clean_text(&name, 64)?;
    if !matches!(action.as_str(), "ask" | "deny") {
        return Err(bad("invalid_action", "拦截规则仅支持 ask 或 deny"));
    }
    let user_id = access.user_id;
    let event = if id.is_some() {
        "tool_gate.rule.update"
    } else {
        "tool_gate.rule.create"
    };
    let detail = json!({"kind": kind, "action": action, "enabled": enabled});
    let id = access.state.db.with_conn(move |conn| {
        if let Some(id) = id {
            let changed = conn.execute(
                "UPDATE tool_intercept_rules SET name=?1, kind=?2, pattern=?3, action=?4, enabled=?5
                 WHERE user_id=?6 AND id=?7",
                params![name, kind, pattern, action, enabled, user_id, id],
            ).map_err(map_rule_error)?;
            require_rule(changed)?;
            Ok(id)
        } else {
            conn.execute(
                "INSERT INTO tool_intercept_rules (user_id, name, kind, pattern, action, enabled, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![user_id, name, kind, pattern, action, enabled, now_unix()],
            ).map_err(map_rule_error)?;
            Ok(conn.last_insert_rowid())
        }
    }).await?;
    access
        .audit(event, &id.to_string(), "success", detail)
        .await;
    Ok(Json(ApiResponse {
        data: json!({"id": id}),
    }))
}

async fn delete_rule(access: Access, Path(id): Path<String>) -> Reply {
    let id = parse_id(&id)?;
    let user_id = access.user_id;
    access
        .state
        .db
        .with_conn(move |conn| {
            require_rule(conn.execute(
                "DELETE FROM tool_intercept_rules WHERE user_id=?1 AND id=?2",
                params![user_id, id],
            )?)
        })
        .await?;
    access
        .audit(
            "tool_gate.rule.delete",
            &id.to_string(),
            "success",
            json!({}),
        )
        .await;
    Ok(Json(ApiResponse {
        data: json!({"id": id}),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionQuery {
    limit: Option<i64>,
}

#[derive(Serialize)]
struct Decision {
    id: i64,
    bot_id: i64,
    run_id: i64,
    tool_id: String,
    rule_id: Option<i64>,
    decision: String,
    decided_by: String,
    arguments_hash: String,
    created_at: i64,
}

#[derive(Serialize)]
struct DecisionList {
    items: Vec<Decision>,
}

async fn list_decisions(
    access: Access,
    query: Result<Query<DecisionQuery>, QueryRejection>,
) -> Reply<DecisionList> {
    let Query(query) = query.map_err(|_| bad("invalid_query", "门禁决策查询参数无效"))?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(bad("invalid_limit", "查询条数应为 1 至 200 之间的整数"));
    }
    let user_id = access.user_id;
    let items = access.state.db.with_conn(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT id, bot_id, run_id, tool_id, rule_id, decision, decided_by, arguments_hash, created_at
             FROM tool_gate_decisions WHERE user_id=?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![user_id, limit], |row| {
            Ok(Decision {
                id: row.get(0)?, bot_id: row.get(1)?, run_id: row.get(2)?, tool_id: row.get(3)?,
                rule_id: row.get(4)?, decision: row.get(5)?, decided_by: row.get(6)?,
                arguments_hash: row.get(7)?, created_at: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    Ok(Json(ApiResponse {
        data: DecisionList { items },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::random_hex,
        db::Db,
        hub_common::{request_json, sha256_hex, spawn_test_app},
    };
    use std::{net::SocketAddr, path::PathBuf};

    const RULES: &str = "/tooling/intercept-rules";
    const DECISIONS: &str = "/tooling/gate-decisions";
    const OWNER: &str = "Authorization: Bearer owner\r\n";
    const OTHER: &str = "Authorization: Bearer other\r\n";
    const READER: &str = "Authorization: Bearer reader\r\n";
    const TOOL: &str = r#"{"name":"Block backups","kind":"tool","pattern":"backup.create","action":"deny","enabled":true}"#;

    async fn app() -> (Db, SocketAddr, PathBuf) {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_unix();
        for (role, permissions) in [
            ("gate_manager", r#"["bots.read","bots.manage"]"#),
            ("gate_reader", r#"["bots.read"]"#),
        ] {
            db.create_role(role.into(), String::new(), permissions.into(), now)
                .await
                .unwrap();
        }
        for (user, role) in [
            ("owner", "gate_manager"),
            ("other", "admin"),
            ("reader", "gate_reader"),
            ("viewer", "viewer"),
        ] {
            let id = db
                .create_user_with_role(user.into(), "!".into(), role, now)
                .await
                .unwrap();
            db.create_session(
                id,
                sha256_hex(user),
                "csrf".into(),
                "127.0.0.1".into(),
                "gate-test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
        }
        let dir = std::env::temp_dir().join(format!("zaook-gate-{}", random_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        let (_, addr) = spawn_test_app(db.clone(), "panel.toml", dir.join("db")).await;
        (db, addr, dir)
    }

    #[tokio::test]
    async fn rules_are_private_canonical_and_audited_without_arguments() {
        let (db, addr, dir) = app().await;
        let mut prefix = json!({
            "name":"  Ask before restart  ", "kind":"argv_prefix", "pattern":["service.restart", "private.service"],
            "action":"ask", "enabled":false
        });
        let created = request_json(addr, "POST", RULES, OWNER, &prefix.to_string(), 200).await;
        let id = created["data"]["id"].as_i64().unwrap();
        let path = format!("{RULES}/{id}");
        prefix["pattern"] = json!(r#"[ "service.restart", "private.service" ]"#);
        request_json(addr, "POST", RULES, OWNER, &prefix.to_string(), 409).await;
        let other = request_json(addr, "GET", RULES, OTHER, "", 200).await;
        assert_eq!(other["data"]["items"], json!([]));
        request_json(addr, "PUT", &path, OTHER, TOOL, 404).await;
        request_json(addr, "DELETE", &path, OTHER, "", 404).await;
        request_json(addr, "POST", RULES, OTHER, &prefix.to_string(), 200).await;
        let listed = request_json(addr, "GET", RULES, OWNER, "", 200).await;
        assert_eq!(listed["data"]["can_manage"], true);
        let item = &listed["data"]["items"][0];
        assert_eq!(item["id"], id);
        assert_eq!(item["name"], "Ask before restart");
        assert_eq!(item["pattern"], r#"["service.restart","private.service"]"#);
        assert_eq!(item["enabled"], false);
        let updated = request_json(addr, "PUT", &path, OWNER, TOOL, 200).await;
        assert_eq!(updated["data"]["id"], id);
        let listed = request_json(addr, "GET", RULES, OWNER, "", 200).await;
        let item = &listed["data"]["items"][0];
        assert_eq!(item["pattern"], "backup.create");
        assert_eq!(item["action"], "deny");
        assert_eq!(item["enabled"], true);
        let deleted = request_json(addr, "DELETE", &path, OWNER, "", 200).await;
        assert_eq!(deleted["data"]["id"], id);
        request_json(addr, "DELETE", &path, OWNER, "", 404).await;
        let audit = db
            .with_conn(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT action, detail FROM audit_logs WHERE actor='owner' AND target=?1
                 AND result='success' AND action LIKE 'tool_gate.rule.%' ORDER BY id",
                )?;
                let rows = stmt.query_map([id.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            audit
                .iter()
                .map(|(event, _)| event.as_str())
                .collect::<Vec<_>>(),
            [
                "tool_gate.rule.create",
                "tool_gate.rule.update",
                "tool_gate.rule.delete"
            ]
        );
        assert!(
            audit
                .iter()
                .all(|(_, detail)| !detail.contains("private.service"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn rejects_malformed_rules_and_conflicting_updates() {
        let (_, addr, dir) = app().await;
        let valid: Value = serde_json::from_str(TOOL).unwrap();
        for (key, value) in [
            ("name", json!(" ")),
            ("name", json!("bad\nname")),
            ("name", json!("x".repeat(65))),
            ("kind", json!("regex")),
            ("action", json!("allow")),
            ("enabled", json!(1)),
            ("user_id", json!(1)),
            ("pattern", json!("apps.list")),
            ("pattern", json!("unknown.tool")),
            ("pattern", json!(["service.restart"])),
        ] {
            let mut input = valid.clone();
            input[key] = value;
            request_json(addr, "POST", RULES, OWNER, &input.to_string(), 400).await;
        }
        let mut prefix = valid;
        prefix["kind"] = json!("argv_prefix");
        for pattern in [
            json!("service.restart"),
            json!([]),
            json!(["apps.list"]),
            json!(["unknown.tool"]),
            json!(["service.restart", "  "]),
            json!(["service.restart", 1]),
            json!(["backup.create", "1", "2", "3", "4", "5", "6", "7", "8"]),
        ] {
            prefix["pattern"] = pattern;
            request_json(addr, "POST", RULES, OWNER, &prefix.to_string(), 400).await;
        }
        request_json(addr, "POST", RULES, OWNER, TOOL, 200).await;
        prefix["pattern"] = json!(["backup.create", "system", "2", "3", "4", "5", "6", "7"]);
        let created = request_json(addr, "POST", RULES, OWNER, &prefix.to_string(), 200).await;
        let path = format!("{RULES}/{}", created["data"]["id"]);
        request_json(addr, "PUT", &path, OWNER, TOOL, 409).await;
        request_json(addr, "PUT", &path, OWNER, r#"{"enabled":false}"#, 400).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn reads_and_writes_require_personal_sessions_with_distinct_permissions() {
        let (db, addr, dir) = app().await;
        db.create_api_key(
            "test".into(),
            "key".into(),
            sha256_hex("gate-key"),
            "admin".into(),
            "[]".into(),
            None,
            now_unix(),
        )
        .await
        .unwrap();
        for path in [RULES, DECISIONS] {
            request_json(addr, "GET", path, "", "", 401).await;
            request_json(
                addr,
                "GET",
                path,
                "Authorization: Bearer viewer\r\n",
                "",
                403,
            )
            .await;
            request_json(addr, "GET", path, "X-API-Key: gate-key\r\n", "", 403).await;
        }
        let rules = request_json(addr, "GET", RULES, READER, "", 200).await;
        assert_eq!(rules["data"]["can_manage"], false);
        request_json(addr, "GET", DECISIONS, READER, "", 200).await;
        request_json(addr, "POST", RULES, READER, TOOL, 403).await;
        let path = format!("{RULES}/1");
        request_json(addr, "PUT", &path, READER, TOOL, 403).await;
        request_json(addr, "DELETE", &path, READER, "", 403).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn history_limits_after_owner_filter_and_orders_equal_timestamps() {
        let (db, addr, dir) = app().await;
        db.with_conn(|conn| {
            for (user, run, rule, decision, actor) in [
                ("owner", 10, Some(7), "deny", "rule"),
                ("owner", 11, None, "allow", "human"),
                ("other", 12, None, "ask", "system"),
            ] {
                conn.execute(
                    "INSERT INTO tool_gate_decisions
                     (user_id, bot_id, run_id, tool_id, rule_id, decision, decided_by, arguments_hash, created_at)
                     SELECT id, 4, ?2, 'service.restart', ?3, ?4, ?5, ?6, 123 FROM users WHERE username=?1",
                    params![user, run, rule, decision, actor, sha256_hex("args")],
                )?;
            }
            Ok(())
        }).await.unwrap();
        let latest =
            request_json(addr, "GET", &format!("{DECISIONS}?limit=1"), OWNER, "", 200).await;
        let items = latest["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["run_id"], 11);
        assert_eq!(items[0].get("rule_id"), Some(&Value::Null));
        assert_eq!(items[0]["decided_by"], "human");
        let history = request_json(addr, "GET", DECISIONS, OWNER, "", 200).await;
        let items = history["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["rule_id"], 7);
        assert_eq!(items[1]["decision"], "deny");
        assert_eq!(items[1]["arguments_hash"], sha256_hex("args"));
        for limit in ["0", "201", "1.5"] {
            request_json(
                addr,
                "GET",
                &format!("{DECISIONS}?limit={limit}"),
                OWNER,
                "",
                400,
            )
            .await;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
