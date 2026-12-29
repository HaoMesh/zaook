use super::*;
use std::{
    net::SocketAddr,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path as FsPath,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const COOKIE: &str = "Cookie: zaook_session=session\r\n";
const CSRF: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";
const BACKUPS: &str = "/system/backups";

struct App {
    root: PathBuf,
    state: AppState,
    addr: SocketAddr,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl App {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zaook-maintenance-{}", random_hex(12)));
        let mut resolved =
            Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data"))).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        resolved.config.server.host = addr.ip().to_string();
        resolved.config.server.port = addr.port();

        // Keep authentication and audit working even when the source is absent or corrupt.
        let db = Db::open(FsPath::new(":memory:")).unwrap();
        let now = now_unix();
        let uid = db
            .create_user("admin".into(), "!".into(), now)
            .await
            .unwrap();
        db.create_session(
            uid,
            sha256_hex("session"),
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

    fn source(&self) -> &FsPath {
        &self.state.config.storage.db_path
    }

    fn backups(&self) -> PathBuf {
        self.root.join("data/backups")
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &str,
        status: u16,
    ) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        // HTTP/1.0 delimits a streamed binary body by EOF, without chunk framing.
        let request = format!(
            "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\n{headers}Content-Length: 0\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let end = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
        let body = response.split_off(end + 4);
        let head = String::from_utf8(response).unwrap();
        assert_eq!(
            head.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            status,
            "{method} {path}: {head}"
        );
        (head, body)
    }

    async fn json(&self, method: &str, path: &str, status: u16) -> Value {
        let headers = if method == "POST" { CSRF } else { COOKIE };
        let (_, body) = self.request(method, path, headers, status).await;
        serde_json::from_slice(&body).unwrap()
    }

    async fn create(&self) -> Value {
        self.json("POST", BACKUPS, 200).await["data"].take()
    }

    async fn list(&self) -> Vec<Value> {
        let mut response = self.json("GET", BACKUPS, 200).await;
        std::mem::take(response["data"]["items"].as_array_mut().unwrap())
    }
}

#[tokio::test]
async fn maintenance_requires_login_cookie_posts_require_csrf_and_monitor_is_optional() {
    let app = App::new().await;
    for (method, path) in [
        ("GET", BACKUPS),
        ("POST", BACKUPS),
        ("GET", "/system/backups/example/download"),
        ("GET", "/system/check"),
        ("GET", "/system/version"),
    ] {
        app.request(method, path, "", 401).await;
    }
    let (_, body) = app.request("POST", BACKUPS, COOKIE, 403).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
        "csrf_failed"
    );
    app.json("POST", "/modules/monitor/disable", 200).await;
    assert!(app.list().await.is_empty());
    app.json("GET", "/system/check", 200).await;
    let response = app.json("GET", "/system/version", 200).await;
    assert_eq!(
        response["data"],
        json!({
            "current_version": env!("CARGO_PKG_VERSION"),
            "repository_url": "https://github.com/HaoMesh/zaook",
            "releases_url": "https://github.com/HaoMesh/zaook/releases",
            "auto_check": false,
            "message": "面板默认不自动联网检查更新，请查看发布页确认新版本",
        })
    );
}

#[tokio::test]
async fn manual_snapshots_stream_both_files_and_audit_only_metadata() {
    let app = App::new().await;
    let db = Db::open(app.source()).unwrap();
    db.set_setting("test", &"x".repeat(160_000)).await.unwrap();
    let created = app.create().await;
    let name = created["name"].as_str().unwrap();
    assert!(name.starts_with("manual-"));
    assert!(created["created_at"].as_i64().unwrap() > 0);
    assert_eq!(created["has_config"], true);
    let dir = app.backups().join(name);
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let manifest: Value =
        serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    let snapshot = fs::read(dir.join("zaook.db")).unwrap();
    assert!(snapshot.len() > 64 * 1024);
    assert_eq!(created["db_size"], snapshot.len());
    assert_eq!(created["created_at"], manifest["created_at"]);
    assert_eq!(manifest["db_size"], snapshot.len());
    let config = fs::read(app.state.config_path.as_path()).unwrap();
    for (query, filename, expected) in [
        ("", "zaook.db", &snapshot),
        ("?file=config", "config.toml", &config),
    ] {
        let path = format!("{BACKUPS}/{name}/download{query}");
        let (head, bytes) = app.request("GET", &path, COOKIE, 200).await;
        assert!(head.contains("content-type: application/octet-stream"));
        assert!(head.contains(&format!(
            "content-disposition: attachment; filename=\"{name}-{filename}\""
        )));
        assert_eq!(&bytes, expected);
    }
    let (logs, total) = app.state.db.list_audit(1, 10, None).await.unwrap();
    assert_eq!(total, 3);
    for row in &logs {
        assert_eq!(row.actor, "admin");
        assert_eq!(row.target, name);
        assert_eq!(row.result, "success");
    }
    assert_eq!(logs[2].action, "system.backup");
    assert_eq!(
        serde_json::from_str::<Value>(&logs[2].detail).unwrap(),
        json!({
            "name": name, "db_size": snapshot.len(), "db_sha256": manifest["db_sha256"],
            "config_included": true,
        })
    );
    for (row, file) in logs.iter().zip(["config", "db"]) {
        assert_eq!(row.action, "system.backup_download");
        assert_eq!(
            serde_json::from_str::<Value>(&row.detail).unwrap(),
            json!({"file": file})
        );
    }
    let next = app.create().await;
    assert_ne!(next["name"], name);
    assert_eq!(app.list().await.len(), 2);
}

#[tokio::test]
async fn list_skips_invalid_and_nested_entries_and_keeps_newest_hundred() {
    let app = App::new().await;
    drop(Db::open(app.source()).unwrap());
    let created = app.create().await;
    let root = app.backups();
    let original = root
        .join(created["name"].as_str().unwrap())
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&original).unwrap()).unwrap();
    fs::write(root.join("stray"), "file").unwrap();
    fs::create_dir_all(root.join("bad/nested")).unwrap();
    fs::write(root.join("bad/manifest.json"), "{").unwrap();
    fs::copy(&original, root.join("bad/nested/manifest.json")).unwrap();
    manifest["config_file"] = Value::Null;
    manifest["config_sha256"] = Value::Null;
    let mut add = |name: &str, timestamp: i64| {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        manifest["created_at"] = json!(timestamp);
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    };
    add("other", 102);
    add("pre-upgrade-103", 103);
    let items = app.list().await;
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0],
        json!({
            "name": created["name"], "created_at": created["created_at"],
            "panel_version": env!("CARGO_PKG_VERSION"), "db_size": created["db_size"],
            "has_config": true, "kind": "manual",
        })
    );
    assert_eq!(items[1]["kind"], "pre-upgrade");
    assert_eq!(items[1]["has_config"], false);
    assert_eq!(items[2]["kind"], "other");
    for i in 1..=101 {
        add(&format!("copy-{i}"), i);
    }
    let items = app.list().await;
    assert_eq!(items.len(), 100);
    assert_eq!(items[0]["name"], created["name"]);
    for (item, timestamp) in items[1..].iter().zip((5..=103).rev()) {
        assert_eq!(item["created_at"], timestamp);
    }
}

#[tokio::test]
async fn backup_errors_cover_missing_database_io_and_optional_config() {
    let app = App::new().await;
    let error = app.json("POST", BACKUPS, 409).await;
    assert_eq!(error["error"]["code"], "backup_no_database");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("数据库")
    );
    assert!(!app.source().exists());
    drop(Db::open(app.source()).unwrap());
    fs::write(app.backups(), "not a directory").unwrap();
    let error = app.json("POST", BACKUPS, 500).await;
    assert_eq!(error["error"]["code"], "io_error");
    fs::remove_file(app.backups()).unwrap();
    fs::remove_file(app.state.config_path.as_path()).unwrap();
    let created = app.create().await;
    assert_eq!(created["has_config"], false);
    let path = format!(
        "{BACKUPS}/{}/download?file=config",
        created["name"].as_str().unwrap()
    );
    assert_eq!(
        app.json("GET", &path, 404).await["error"]["code"],
        "backup_not_found"
    );
}

#[tokio::test]
async fn download_rejects_traversal_invalid_selectors_symlinks_and_non_files() {
    let app = App::new().await;
    drop(Db::open(app.source()).unwrap());
    let created = app.create().await;
    let name = created["name"].as_str().unwrap();
    for invalid in [
        "..%2Fx",
        ".hidden",
        "a..b",
        "a%2Fb",
        "a%22b",
        &"a".repeat(129),
    ] {
        let path = format!("{BACKUPS}/{invalid}/download");
        assert_eq!(
            app.json("GET", &path, 400).await["error"]["code"],
            "bad_request"
        );
    }
    let path = format!("{BACKUPS}/{name}/download");
    for query in ["file=other", "file=", "file=db&file=config"] {
        let error = app.json("GET", &format!("{path}?{query}"), 400).await;
        assert_eq!(error["error"]["code"], "bad_request");
    }
    let missing = app
        .json("GET", "/system/backups/missing/download", 404)
        .await;
    assert_eq!(
        missing["error"],
        json!({"code": "backup_not_found", "message": "备份文件不存在"})
    );

    let root = app.backups();
    let dir = root.join(name);
    let manifest_path = dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let custom = "copy\"\r\n.db";
    fs::rename(dir.join("zaook.db"), dir.join(custom)).unwrap();
    manifest["db_file"] = json!(custom);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let (head, data) = app
        .request("GET", &format!("{path}?file=db"), COOKIE, 200)
        .await;
    assert_eq!(data, fs::read(dir.join(custom)).unwrap());
    assert!(head.contains(&format!("filename=\"{name}-copy___.db\"")));
    manifest["db_file"] = json!("../zaook.db");
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    app.json("GET", &path, 404).await;
    manifest["db_file"] = json!("zaook.db");
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    symlink(app.source(), dir.join("zaook.db")).unwrap();
    app.json("GET", &path, 404).await;
    fs::remove_file(dir.join("zaook.db")).unwrap();
    fs::create_dir(dir.join("zaook.db")).unwrap();
    app.json("GET", &path, 404).await;
    fs::remove_file(&manifest_path).unwrap();
    app.json("GET", &format!("{path}?file=config"), 404).await;
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let longest = "a".repeat(128);
    fs::rename(&dir, root.join(&longest)).unwrap();
    app.request(
        "GET",
        &format!("{BACKUPS}/{longest}/download?file=config"),
        COOKIE,
        200,
    )
    .await;
    fs::rename(root.join(&longest), &dir).unwrap();
    let outside = app.root.join("outside");
    fs::rename(&dir, &outside).unwrap();
    symlink(&outside, &dir).unwrap();
    app.json("GET", &format!("{path}?file=config"), 404).await;
    assert!(app.list().await.is_empty());
}

#[tokio::test]
async fn check_reports_busy_port_as_warning_and_corrupt_database_as_failure() {
    let app = App::new().await;
    drop(Db::open(app.source()).unwrap());
    let good = app.json("GET", "/system/check", 200).await;
    assert_eq!(good["data"]["ok"], true);
    let items = good["data"]["items"].as_array().unwrap();
    assert!(items.iter().any(|item| item["level"] == "ok"));
    assert!(
        items
            .iter()
            .any(|item| item["level"] == "warn"
                && item["message"].as_str().unwrap().contains("端口"))
    );
    assert!(
        items
            .iter()
            .all(|item| !item["message"].as_str().unwrap().is_empty())
    );

    fs::write(app.source(), "not a database").unwrap();
    let bad = app.json("GET", "/system/check", 200).await;
    assert_eq!(bad["data"]["ok"], false);
    assert!(bad["data"]["items"].as_array().unwrap().iter().any(|item| {
        item["level"] == "fail" && item["message"].as_str().unwrap().contains("数据库")
    }));
}
