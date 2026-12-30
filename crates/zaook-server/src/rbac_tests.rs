use std::{net::SocketAddr, path::Path as FsPath};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::{
    api::AppState,
    auth::{
        builtin_role_permissions, hash_password, is_known_permission, now_unix,
        parse_permissions_json, sha256_hex,
    },
    config::Config,
    db::Db,
    metrics::MetricsHub,
};

struct App {
    root: std::path::PathBuf,
    state: AppState,
    addr: SocketAddr,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl App {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zaook-rbac-{}", crate::auth::random_hex(12)));
        let mut resolved =
            Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data"))).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        resolved.config.server.host = addr.ip().to_string();
        resolved.config.server.port = addr.port();
        resolved.config.security.login_max_attempts = 2;

        let db = Db::open(FsPath::new(":memory:")).unwrap();
        let now = now_unix();
        let hash = hash_password("password123").unwrap();
        let admin_id = db
            .create_user_with_role("admin".into(), hash.clone(), "admin", now)
            .await
            .unwrap();
        db.create_session(
            admin_id,
            sha256_hex("admin-session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now,
            now + 3600,
        )
        .await
        .unwrap();
        let viewer_id = db
            .create_user_with_role("viewer".into(), hash, "viewer", now)
            .await
            .unwrap();
        db.create_session(
            viewer_id,
            sha256_hex("viewer-session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now,
            now + 3600,
        )
        .await
        .unwrap();
        let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
            .await
            .unwrap();
        let router = crate::api_router(state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { root, state, addr }
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let payload = body.map(|b| b.to_string()).unwrap_or_default();
        let auth = if token.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {token}\r\n")
        };
        let request = format!(
            "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let end = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
        let body_bytes = response.split_off(end + 4);
        let head = String::from_utf8(response).unwrap();
        let status = head
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn get(&self, path: &str, token: &str) -> (u16, Value) {
        self.request("GET", path, token, None).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> (u16, Value) {
        self.request("POST", path, token, Some(&body)).await
    }

    async fn put(&self, path: &str, token: &str, body: Value) -> (u16, Value) {
        self.request("PUT", path, token, Some(&body)).await
    }

    async fn delete(&self, path: &str, token: &str) -> (u16, Value) {
        self.request("DELETE", path, token, None).await
    }

    async fn create_role(&self, name: &str, permissions: &[&str]) -> i64 {
        let (status, body) = self
            .post(
                "/roles",
                "admin-session",
                json!({ "name": name, "description": "test", "permissions": permissions }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body["data"]["id"].as_i64().unwrap()
    }

    async fn create_user(&self, username: &str, role: &str) -> u16 {
        let (status, _) = self
            .post(
                "/users",
                "admin-session",
                json!({ "username": username, "password": "password123", "role": role }),
            )
            .await;
        status
    }

    async fn login(&self, username: &str, password: &str) -> (u16, Value) {
        self.post(
            "/auth/login",
            "",
            json!({ "username": username, "password": password }),
        )
        .await
    }
}

#[tokio::test]
async fn seeded_builtin_roles_match_static_permissions() {
    let app = App::new().await;
    let roles = app.state.db.list_roles().await.unwrap();
    assert_eq!(roles.len(), 3);
    for row in &roles {
        assert!(row.builtin, "{} should be builtin", row.name);
        let stored = parse_permissions_json(&row.permissions_json);
        let expected = builtin_role_permissions(&row.name).unwrap();
        assert_eq!(stored, expected, "role {}", row.name);
    }
    for role in ["operator", "viewer"] {
        for perm in builtin_role_permissions(role).unwrap() {
            assert!(is_known_permission(&perm), "{perm} missing from catalog");
        }
    }
}

#[tokio::test]
async fn role_crud_enforces_builtin_and_permission_limits() {
    let app = App::new().await;

    let (status, body) = app.get("/roles", "admin-session").await;
    assert_eq!(status, 200);
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let admin_id = items.iter().find(|r| r["name"] == "admin").unwrap()["id"]
        .as_i64()
        .unwrap();

    let (status, body) = app
        .post(
            "/roles",
            "admin-session",
            json!({
                "name": "ops-limited",
                "description": "受限运维",
                "permissions": ["files.read", "ops.read", "files.read"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["builtin"], false);
    assert_eq!(
        body["data"]["permissions"],
        json!(["files.read", "ops.read"])
    );
    let role_id = body["data"]["id"].as_i64().unwrap();

    // duplicate / invalid permission / builtin lock
    let (status, _) = app
        .post(
            "/roles",
            "admin-session",
            json!({ "name": "ops-limited", "permissions": [] }),
        )
        .await;
    assert_eq!(status, 409);
    let (status, body) = app
        .post(
            "/roles",
            "admin-session",
            json!({ "name": "bad-perm", "permissions": ["root.everything"] }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_permission");
    let (status, body) = app
        .put(
            &format!("/roles/{admin_id}"),
            "admin-session",
            json!({ "name": "root", "description": "", "permissions": ["system.read"] }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "builtin_role_immutable");
    let (status, body) = app
        .delete(&format!("/roles/{admin_id}"), "admin-session")
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "builtin_role_immutable");

    // custom role assignment + delete guard
    assert_eq!(app.create_user("opsuser", "ops-limited").await, 200);
    let (status, body) = app
        .delete(&format!("/roles/{role_id}"), "admin-session")
        .await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "role_in_use");

    // rename keeps user assignment in sync
    let (status, body) = app
        .put(
            &format!("/roles/{role_id}"),
            "admin-session",
            json!({
                "name": "ops-limited-2",
                "description": "renamed",
                "permissions": ["files.read"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["name"], "ops-limited-2");
    let users = app.state.db.list_users().await.unwrap();
    assert_eq!(
        users.iter().find(|u| u.username == "opsuser").unwrap().role,
        "ops-limited-2"
    );

    // delegated role manager cannot grant permissions beyond its own
    let (status, _) = app
        .post(
            "/roles",
            "admin-session",
            json!({
                "name": "delegated",
                "permissions": ["users.manage", "files.read"]
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(app.create_user("deleg", "delegated").await, 200);
    let deleg = app
        .state
        .db
        .find_user_by_username("deleg")
        .await
        .unwrap()
        .unwrap();
    app.state
        .db
        .create_session(
            deleg.id,
            sha256_hex("deleg-session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now_unix(),
            now_unix() + 3600,
        )
        .await
        .unwrap();

    let (status, body) = app
        .post(
            "/roles",
            "deleg-session",
            json!({ "name": "escalated", "permissions": ["files.write"] }),
        )
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission_escalation");
    let (status, _) = app
        .post(
            "/roles",
            "deleg-session",
            json!({ "name": "fine", "permissions": ["files.read"] }),
        )
        .await;
    assert_eq!(status, 200);
    let (status, body) = app
        .put("/users/3", "deleg-session", json!({ "role": "admin" }))
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission_escalation");
    let (status, _) = app.get("/roles", "deleg-session").await;
    assert_eq!(status, 200);

    // removing users.manage from the custom role takes effect immediately
    let delegated_id = app
        .state
        .db
        .find_role_by_name("delegated")
        .await
        .unwrap()
        .unwrap()
        .id;
    let (status, _) = app
        .put(
            &format!("/roles/{delegated_id}"),
            "admin-session",
            json!({
                "name": "delegated",
                "description": "",
                "permissions": ["files.read"]
            }),
        )
        .await;
    assert_eq!(status, 200);
    let (status, _) = app.get("/roles", "deleg-session").await;
    assert_eq!(status, 403);

    // after moving the user away the custom role can be deleted
    let (status, _) = app
        .put("/users/3", "admin-session", json!({ "role": "viewer" }))
        .await;
    assert_eq!(status, 200);
    let (status, _) = app
        .delete(&format!("/roles/{role_id}"), "admin-session")
        .await;
    assert_eq!(status, 200);

    let (rows, _) = app
        .state
        .db
        .list_audit(1, 50, Some("roles.".into()))
        .await
        .unwrap();
    let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"roles.create"));
    assert!(actions.contains(&"roles.update"));
    assert!(actions.contains(&"roles.delete"));
}

#[tokio::test]
async fn api_key_lifecycle_scopes_expiry_and_revoke() {
    let app = App::new().await;

    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({ "name": "ci", "role": "viewer", "scopes": [] }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let key = body["data"]["key"].as_str().unwrap().to_string();
    let prefix = body["data"]["key_prefix"].as_str().unwrap().to_string();
    let key_id = body["data"]["id"].as_i64().unwrap();
    assert!(key.starts_with("zk_"));
    assert_eq!(prefix.len(), 11);
    assert!(key.starts_with(&prefix));

    let (status, body) = app.get("/api-keys", "admin-session").await;
    assert_eq!(status, 200);
    let listed = &body["data"]["items"][0];
    assert_eq!(listed["key_prefix"], prefix);
    assert!(listed.get("key").is_none());
    assert!(listed.get("key_hash").is_none());
    assert_eq!(listed["status"], "active");

    // viewer role allows system.read
    let (status, _) = app.get("/system/info", &key).await;
    assert_eq!(status, 200);
    // viewer role cannot manage roles
    let (status, _) = app.get("/roles", &key).await;
    assert_eq!(status, 403);

    // scoped key: only system.read allowed
    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({
                "name": "scoped",
                "role": "viewer",
                "scopes": ["system.read"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let scoped = body["data"]["key"].as_str().unwrap().to_string();
    let (status, _) = app.get("/system/info", &scoped).await;
    assert_eq!(status, 200);
    let (status, _) = app.get("/files/list?path=/", &scoped).await;
    assert_eq!(status, 403);

    // scope/role validation
    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({
                "name": "too-wide",
                "role": "viewer",
                "scopes": ["users.manage"]
            }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "scope_exceeds_role");
    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({
                "name": "bogus",
                "role": "viewer",
                "scopes": ["bogus.perm"]
            }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_permission");
    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({
                "name": "past",
                "role": "viewer",
                "expires_at": now_unix() - 10
            }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_expiry");

    // update then revoke: revocation is immediate
    let (status, body) = app
        .put(
            &format!("/api-keys/{key_id}"),
            "admin-session",
            json!({
                "name": "ci-renamed",
                "role": "viewer",
                "scopes": ["system.read"]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["name"], "ci-renamed");
    let (status, body) = app
        .post(
            &format!("/api-keys/{key_id}/revoke"),
            "admin-session",
            json!({}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["status"], "revoked");
    let (status, _) = app.get("/system/info", &key).await;
    assert_eq!(status, 401);
    let (status, body) = app
        .put(
            &format!("/api-keys/{key_id}"),
            "admin-session",
            json!({ "name": "x", "role": "viewer", "scopes": [] }),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "api_key_revoked");

    // expired keys are rejected immediately
    let (status, body) = app
        .post(
            "/api-keys",
            "admin-session",
            json!({
                "name": "expiring",
                "role": "viewer",
                "expires_at": now_unix() + 3600
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let expiring = body["data"]["key"].as_str().unwrap().to_string();
    let expiring_id = body["data"]["id"].as_i64().unwrap();
    let (status, _) = app.get("/system/info", &expiring).await;
    assert_eq!(status, 200);
    app.state
        .db
        .with_conn(move |c| {
            c.execute(
                "UPDATE api_keys SET expires_at = ?1 WHERE id = ?2",
                rusqlite::params![now_unix() - 1, expiring_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let (status, _) = app.get("/system/info", &expiring).await;
    assert_eq!(status, 401);

    // delegated user cannot mint a key with a role beyond its own permissions
    let (status, _) = app
        .post(
            "/roles",
            "admin-session",
            json!({
                "name": "delegated",
                "permissions": ["users.manage", "files.read"]
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(app.create_user("deleg", "delegated").await, 200);
    let deleg = app
        .state
        .db
        .find_user_by_username("deleg")
        .await
        .unwrap()
        .unwrap();
    app.state
        .db
        .create_session(
            deleg.id,
            sha256_hex("deleg-session"),
            "csrf".into(),
            "127.0.0.1".into(),
            "test".into(),
            now_unix(),
            now_unix() + 3600,
        )
        .await
        .unwrap();
    let (status, body) = app
        .post(
            "/api-keys",
            "deleg-session",
            json!({ "name": "admin-key", "role": "admin" }),
        )
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission_escalation");

    // viewer cannot manage API keys at all
    let (status, _) = app.get("/api-keys", "viewer-session").await;
    assert_eq!(status, 403);

    let (status, _) = app
        .delete(&format!("/api-keys/{key_id}"), "admin-session")
        .await;
    assert_eq!(status, 200);

    let (rows, _) = app
        .state
        .db
        .list_audit(1, 100, Some("api_key.".into()))
        .await
        .unwrap();
    let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"api_key.create"));
    assert!(actions.contains(&"api_key.update"));
    assert!(actions.contains(&"api_key.revoke"));
    assert!(actions.contains(&"api_key.delete"));
    assert!(actions.contains(&"api_key.use"));
    let use_row = rows.iter().find(|r| r.action == "api_key.use").unwrap();
    assert!(use_row.actor.starts_with("api-key:"));
    assert!(use_row.detail.contains("key_prefix"));
    assert!(!use_row.detail.contains(&key));
}

#[tokio::test]
async fn login_logs_record_and_filter() {
    let app = App::new().await;

    let (status, _) = app.login("admin", "wrong-password").await;
    assert_eq!(status, 401);
    let (status, _) = app.login("admin", "wrong-password").await;
    assert_eq!(status, 429);
    // pre-locked attempt is recorded as locked/rate_limited
    let (status, _) = app.login("admin", "password123").await;
    assert_eq!(status, 429);

    // successful login for another user
    let (status, body) = app.login("viewer", "password123").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["role"], "viewer");
    assert_eq!(
        body["data"]["permissions"],
        json!(builtin_role_permissions("viewer").unwrap())
    );

    let (status, body) = app.get("/auth/login-logs", "admin-session").await;
    assert_eq!(status, 200, "{body}");
    let total = body["data"]["total"].as_u64().unwrap();
    assert!(total >= 4, "{body}");
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items[0]["result"], "success");
    assert_eq!(items[0]["username"], "viewer");

    let (_, body) = app
        .get("/auth/login-logs?result=failed", "admin-session")
        .await;
    let failed = body["data"]["items"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["reason"], "invalid_credentials");

    let (_, body) = app
        .get("/auth/login-logs?result=locked", "admin-session")
        .await;
    let locked = body["data"]["items"].as_array().unwrap();
    assert_eq!(locked.len(), 2);
    assert!(
        locked
            .iter()
            .any(|row| row["reason"] == "too_many_attempts")
    );
    assert!(locked.iter().any(|row| row["reason"] == "rate_limited"));

    let (_, body) = app
        .get("/auth/login-logs?ip=127.0.0.1", "admin-session")
        .await;
    assert_eq!(body["data"]["total"].as_u64().unwrap(), total);
    let (_, body) = app
        .get("/auth/login-logs?ip=203.0.113.9", "admin-session")
        .await;
    assert_eq!(body["data"]["total"].as_u64().unwrap(), 0);

    let (_, body) = app
        .get("/auth/login-logs?from=1&to=2", "admin-session")
        .await;
    assert_eq!(body["data"]["total"].as_u64().unwrap(), 0);
    let (status, body) = app
        .get("/auth/login-logs?from=100&to=1", "admin-session")
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_time_range");
    let (status, body) = app
        .get("/auth/login-logs?result=bogus", "admin-session")
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_result_filter");

    // login logs require sessions.manage
    let (status, _) = app.get("/auth/login-logs", "viewer-session").await;
    assert_eq!(status, 403);
    let (status, _) = app.get("/auth/login-logs", "").await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn auth_status_exposes_effective_permissions_for_custom_roles() {
    let app = App::new().await;
    let (status, body) = app.get("/auth/status", "admin-session").await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["permissions"], json!(["*"]));

    let (status, body) = app.get("/auth/status", "viewer-session").await;
    assert_eq!(status, 200);
    assert_eq!(
        body["data"]["permissions"],
        json!(builtin_role_permissions("viewer").unwrap())
    );

    app.create_role("file-reader", &["files.read", "system.read"])
        .await;
    assert_eq!(app.create_user("reader", "file-reader").await, 200);
    let (status, body) = app.login("reader", "password123").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"]["permissions"],
        json!(["files.read", "system.read"])
    );
    let token = body["data"]["token"].as_str().unwrap();
    let (status, _) = app.get("/system/info", token).await;
    assert_eq!(status, 200);
    let (status, _) = app.get("/roles", token).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn operator_viewer_custom_roles_and_resource_scopes_regression() {
    let app = App::new().await;

    // 运维可读系统信息但不可管理用户/访问策略；只读不可写入。
    assert_eq!(app.create_user("ops", "operator").await, 200);
    let (status, body) = app.login("ops", "password123").await;
    assert_eq!(status, 200, "{body}");
    let op = body["data"]["token"].as_str().unwrap().to_string();
    assert_eq!(app.get("/system/info", &op).await.0, 200);
    assert_eq!(app.get("/users", &op).await.0, 403);
    assert_eq!(app.get("/settings/access", &op).await.0, 403);
    assert_eq!(app.get("/roles", "viewer-session").await.0, 403);
    assert_eq!(
        app.post(
            "/files/mkdir",
            "viewer-session",
            json!({"path": "/tmp/zaook-rbac-viewer-denied"})
        )
        .await
        .0,
        403
    );

    // 资源作用域：按用户限制文件/网站/数据库/服务/容器。
    let users = app.get("/users", "admin-session").await.1;
    let ops_id = users["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["username"] == "ops")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let scopes = json!({"items": [
        {"resource_type": "files", "resource_id": "/srv", "actions": ["read"]},
        {"resource_type": "website", "resource_id": "a.com", "actions": ["read"]},
        {"resource_type": "database", "resource_id": "db1", "actions": ["manage"]},
        {"resource_type": "service", "resource_id": "nginx.service", "actions": ["read"]},
        {"resource_type": "docker", "resource_id": "c1", "actions": ["read"]}
    ]});
    assert_eq!(
        app.put(&format!("/users/{ops_id}/scopes"), "admin-session", scopes)
            .await
            .0,
        200
    );

    assert_eq!(app.get("/files/list?path=/etc", &op).await.0, 403);
    assert_ne!(app.get("/files/list?path=/srv", &op).await.0, 403);
    assert_eq!(app.get("/services/other.service/journal", &op).await.0, 403);
    assert_ne!(app.get("/services/nginx.service/journal", &op).await.0, 403);
    assert_eq!(app.get("/docker/containers/c2/logs", &op).await.0, 403);
    assert_ne!(app.get("/docker/containers/c1/logs", &op).await.0, 403);

    for (name, body) in [
        (
            "db1",
            json!({"name": "db1", "driver": "sqlite", "database_path": "/tmp"}),
        ),
        (
            "db2",
            json!({"name": "db2", "driver": "sqlite", "database_path": "/tmp"}),
        ),
    ] {
        let (status, resp) = app.post("/databases", "admin-session", body).await;
        assert_eq!(status, 200, "{name}: {resp}");
    }
    let dbs = app.get("/databases", "admin-session").await.1;
    let db_id = |name: &str| {
        dbs["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == name)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(
        app.get(&format!("/databases/{}/databases", db_id("db2")), &op)
            .await
            .0,
        403
    );
    assert_ne!(
        app.get(&format!("/databases/{}/databases", db_id("db1")), &op)
            .await
            .0,
        403
    );

    let now = now_unix();
    let site_id = app
        .state
        .db
        .with_conn(move |conn| {
            crate::website::upsert_website(
                conn,
                &crate::website::Website {
                    id: 0,
                    name: "site-a".into(),
                    domains: vec!["a.com".into()],
                    kind: "static".into(),
                    root_dir: "/var/www/a".into(),
                    upstream: String::new(),
                    listen_port: 80,
                    ssl_cert: String::new(),
                    ssl_key: String::new(),
                    enabled: false,
                    settings: Default::default(),
                    created_at: now,
                    updated_at: now,
                },
            )
        })
        .await
        .unwrap();
    let other_id = app
        .state
        .db
        .with_conn(move |conn| {
            crate::website::upsert_website(
                conn,
                &crate::website::Website {
                    id: 0,
                    name: "site-b".into(),
                    domains: vec!["b.com".into()],
                    kind: "static".into(),
                    root_dir: "/var/www/b".into(),
                    upstream: String::new(),
                    listen_port: 80,
                    ssl_cert: String::new(),
                    ssl_key: String::new(),
                    enabled: false,
                    settings: Default::default(),
                    created_at: now,
                    updated_at: now,
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(
        app.get(&format!("/website/{site_id}/config"), &op).await.0,
        200
    );
    assert_eq!(
        app.get(&format!("/website/{other_id}/config"), &op).await.0,
        403
    );

    // 自定义角色不能授予超出自身的权限，且可被管理员限制。
    let mgr_role = app.create_role("user-mgr", &["users.manage"]).await;
    assert!(mgr_role > 0);
    assert_eq!(app.create_user("mgr", "user-mgr").await, 200);
    let (_, body) = app.login("mgr", "password123").await;
    let mgr = body["data"]["token"].as_str().unwrap();
    let (status, body) = app
        .post(
            "/users",
            mgr,
            json!({"username": "root2", "password": "password123", "role": "admin"}),
        )
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission_escalation");
}
