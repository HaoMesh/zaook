use super::*;

fn search(params: Value) -> Value {
    let query = serde_json::from_value(params).unwrap();
    serde_json::to_value(crate::files::find(query).unwrap()).unwrap()
}

#[test]
fn search_filters_files_and_directories_without_following_links() {
    let dir = Temp::new();
    let root = dir.path("");
    mkdir(&dir.path("logs")).unwrap();
    mkdir(&dir.path("logs/proc")).unwrap();
    fs::write(dir.path("logs/proc/Über.LOG"), "abc").unwrap();
    fs::write(dir.path("other.log"), "abcd").unwrap();
    symlink(&root, dir.path("logs/proc/loop")).unwrap();
    symlink("other.log", dir.path("alias")).unwrap();
    symlink("gone", dir.path("bad-link")).unwrap();
    let time = UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_456);
    for path in ["logs", "logs/proc/Über.LOG"] {
        File::open(dir.path(path))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    let all = search(json!({"root":root,"q":""}));
    assert_eq!(all["truncated"], false);
    assert_eq!(all["scanned"], 7);
    assert!(all["elapsed_ms"].is_u64());
    let names: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["logs", "proc", "Über.LOG", "other.log"]);

    let filtered = search(json!({
        "root":root, "q":"ÜBER.lo", "kind":"file", "min_size":3, "max_size":3,
        "mtime_after":1700000000, "mtime_before":1700000000
    }));
    assert_eq!(
        filtered["items"],
        json!([{
            "name":"Über.LOG", "path":dir.path("logs/proc/Über.LOG"), "kind":"file",
            "size":3, "mtime_ms":1700000000456_i64
        }])
    );
    let dirs = search(json!({"root":root,"kind":"dir","max_size":0,"q":"LOG"}));
    assert_eq!(
        dirs["items"],
        json!([{
            "name":"logs", "path":dir.path("logs"), "kind":"dir", "size":0, "mtime_ms":1700000000456_i64
        }])
    );
    for params in [
        json!({"root":root,"kind":"dir","min_size":1}),
        json!({"root":root,"kind":"file","max_size":2}),
        json!({"root":root,"kind":"file","min_size":5}),
        json!({"root":root,"q":"Über","mtime_after":1700000001}),
        json!({"root":root,"q":"logs","mtime_before":1699999999}),
    ] {
        assert_eq!(search(params)["items"], json!([]));
    }
    let limited = search(json!({"root":root,"limit":1}));
    assert_eq!(limited["items"].as_array().unwrap().len(), 1);
    assert_eq!(limited["truncated"], true);
    for path in ["/proc", "/sys", "/dev", "/run", "/dev/pts", "/tmp/../proc"] {
        let excluded = search(json!({"root":path}));
        assert_eq!(excluded["scanned"], 0, "{path}");
        assert_eq!(excluded["items"], json!([]));
    }
}

#[tokio::test]
async fn find_route_checks_input_and_does_not_audit() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let addr = serve(&state).await;
    let root = dir.path("");
    fs::write(dir.path("file"), "1234").unwrap();
    symlink(&root, dir.path("link")).unwrap();
    let uri =
        format!("/files/find?root={root}&kind=file&min_size=4&max_size=4&mtime_after=0&limit=1000");
    send(addr, "GET", &uri, "", b"", 401).await;
    let data = send(addr, "GET", &uri, COOKIE_CSRF, b"", 200).await;
    assert_eq!(data["data"]["items"][0]["path"], dir.path("file"));
    assert_eq!(data["data"]["truncated"], false);
    for (query, status, code) in [
        ("".into(), 400, "invalid_path"),
        ("root=relative".into(), 400, "invalid_path"),
        (format!("root={root}absent"), 404, "file_not_found"),
        (format!("root={root}file"), 400, "not_directory"),
        (format!("root={root}link/"), 400, "not_directory"),
        (format!("root={root}&kind=symlink"), 400, "bad_request"),
        (format!("root={root}&limit=0"), 400, "bad_request"),
        (format!("root={root}&limit=1001"), 400, "bad_request"),
        (format!("root={root}&min_size=-1"), 400, "bad_request"),
    ] {
        let uri = format!("/files/find?{query}");
        let result = send(addr, "GET", &uri, COOKIE_CSRF, b"", status).await;
        assert_eq!(result["error"]["code"], code);
    }
    let (_, total) = state
        .db
        .list_audit(1, 10, Some("files.find".into()))
        .await
        .unwrap();
    assert_eq!(total, 0);
}
