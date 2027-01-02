use super::*;
use crate::{
    api::{self, AppState},
    auth::now_unix,
    config::Config,
    db::Db,
    metrics::MetricsHub,
};
use axum::{
    body::{Body, to_bytes},
    handler::Handler,
    http::{Request, header},
    response::Response,
};
use flate2::read::GzDecoder;
use std::os::unix::fs::symlink;

mod batch_rename;
mod extract;
mod find;
mod preview;

pub(super) struct Temp(pub(super) PathBuf);

impl Temp {
    pub(super) fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("zaook-files-{}", random_hex(12)));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    pub(super) fn path(&self, sub: &str) -> String {
        self.0.join(sub).to_str().unwrap().to_owned()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rejected<T>(result: Result<T, AppError>, status: StatusCode, code: &str) -> AppError {
    let err = result.err().expect("request should fail");
    assert_eq!(err.status(), status, "{err}");
    assert_eq!(err.code(), code);
    err
}

#[test]
fn validates_absolute_paths_without_resolving_missing_targets() {
    for path in ["", "relative", "a/b", "C:\\file", "/a\0b"] {
        rejected(checked_path(path), StatusCode::BAD_REQUEST, "invalid_path");
    }
    assert_eq!(checked_path("/").unwrap(), Path::new("/"));
    assert_eq!(checked_path("//a/./new//").unwrap().as_os_str(), "/a/new");
    assert_eq!(checked_path("/a/../b").unwrap(), Path::new("/a/../b"));
    rejected(
        basename(Path::new("/")),
        StatusCode::BAD_REQUEST,
        "invalid_path",
    );
}

#[test]
fn accepts_only_three_octal_digits_with_optional_zero() {
    for (mode, expected) in [("000", 0), ("0000", 0), ("0644", 0o644), ("777", 0o777)] {
        assert_eq!(parse_mode(mode).unwrap(), expected);
    }
    for mode in [
        "",
        "64",
        "888",
        "0708",
        "1700",
        "04755",
        "+77",
        " 644",
        "600\n",
        "６４４",
    ] {
        rejected(parse_mode(mode), StatusCode::BAD_REQUEST, "invalid_mode");
    }
}

#[test]
fn filters_names_and_extensions_but_keeps_matching_directories() {
    let query = ListQuery {
        q: "ÜB".into(),
        ext: "log".into(),
        ..ListQuery::default()
    };
    let matches = query.filter();
    assert!(matches("über.LOG", false));
    assert!(!matches("über.txt", false));
    assert!(!matches("debug.log", false));
    assert!(matches("über.txt", true));
    assert!(!matches("other", true));
}

#[test]
fn paginates_after_sorting_with_stable_ties_and_bounded_sizes() {
    let dir = Temp::new();
    let entries = || {
        [("Z", 2, 1), ("a", 3, 2), ("b", 1, 2)]
            .into_iter()
            .map(|(name, size, mtime_ms)| Entry {
                name: name.into(),
                size,
                mtime_ms,
                ..stat(&dir.path("")).unwrap()
            })
            .collect()
    };
    let mut query: ListQuery = serde_json::from_value(json!({})).unwrap();
    assert_eq!(
        (query.path.as_str(), query.page, query.page_size),
        ("/", 1, 80)
    );
    query.page = 2;
    query.page_size = 1;
    let page = query.paginate(dir.0.clone(), entries());
    assert_eq!(page.total, 3);
    assert_eq!(page.entries[0].name, "b");
    query.sort = "size".into();
    query.order = "desc".into();
    assert_eq!(
        query.paginate(dir.0.clone(), entries()).entries[0].name,
        "Z"
    );
    query.sort = "mtime".into();
    query.order = "asc".into();
    assert_eq!(
        query.paginate(dir.0.clone(), entries()).entries[0].name,
        "a"
    );
    query.page = usize::MAX;
    query.page_size = 9999;
    let beyond = query.paginate(dir.0.clone(), entries());
    assert_eq!(beyond.page_size, 200);
    assert!(beyond.entries.is_empty());
}

#[test]
fn list_and_stat_describe_links_themselves_including_dangling_links() {
    let dir = Temp::new();
    let path = dir.path(".link");
    symlink("missing", &path).unwrap();
    let meta = fs::symlink_metadata(&path).unwrap();
    let entry = stat(&format!("{path}/")).unwrap();
    assert_eq!(entry.kind, "symlink");
    assert_eq!(entry.size, 7);
    assert_eq!(entry.symlink_target.as_deref(), Some("missing"));
    assert_eq!(entry.blocks_bytes, meta.blocks() * 512);
    assert_eq!((entry.uid, entry.gid), (meta.uid(), meta.gid()));
    assert!(entry.is_hidden);
    assert_eq!(entry.mode, "0777");
    assert_eq!(
        entry.mtime_ms,
        meta.modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    );
    let listing = list(ListQuery {
        path: dir.path(""),
        ..ListQuery::default()
    })
    .unwrap();
    assert_eq!(listing.total, 1);
    assert_eq!(listing.entries[0].path, path);
    assert_eq!(stat("/").unwrap().name, "/");
}

#[test]
fn hidden_filter_precedes_pagination_and_total() {
    let dir = Temp::new();
    mkdir(&dir.path(".dir")).unwrap();
    for file in [".file", "a", "b"] {
        fs::write(dir.path(file), []).unwrap();
    }
    for show_hidden in ["0", "false", "1", "true"] {
        let page = list(ListQuery {
            path: dir.path(""),
            show_hidden: Some(show_hidden.into()),
            page_size: 1,
            page: 2,
            ..ListQuery::default()
        })
        .unwrap();
        let expected = if matches!(show_hidden, "0" | "false") {
            (2, "b")
        } else {
            (4, ".file")
        };
        assert_eq!((page.total, page.entries[0].name.as_str()), expected);
    }
}

#[test]
fn text_limit_utf8_and_directory_errors() {
    let dir = Temp::new();
    let path = dir.path("data");
    let file = File::create(&path).unwrap();
    file.set_len(TEXT_LIMIT).unwrap();
    assert_eq!(read(&path).unwrap().size, TEXT_LIMIT);
    file.set_len(TEXT_LIMIT + 1).unwrap();
    rejected(read(&path), StatusCode::PAYLOAD_TOO_LARGE, "file_too_large");
    fs::write(&path, [0xff, 0xfe]).unwrap();
    rejected(
        read(&path),
        StatusCode::UNPROCESSABLE_ENTITY,
        "file_not_text",
    );
    rejected(read(&dir.path("")), StatusCode::BAD_REQUEST, "is_directory");
}

#[test]
fn writes_preserve_mode_and_backup_exactly_the_hashed_version() {
    let dir = Temp::new();
    let path = dir.path("config");
    let save = |content: &str, base| {
        write(
            WriteBody {
                path: path.clone(),
                content: content.into(),
                base_sha256: base,
                confirm: true,
            },
            &dir.0,
        )
    };
    let created = save("abc", None).unwrap();
    assert!(created["backup_path"].is_null());
    assert_eq!(stat(&path).unwrap().mode, "0644");
    let text = read(&path).unwrap();
    assert_eq!(
        text.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(created["sha256"], text.sha256);
    chmod(ChmodBody {
        path: path.clone(),
        mode: "600".into(),
    })
    .unwrap();
    let before = fs::metadata(&path).unwrap();
    let saved = save("新内容", Some(text.sha256.clone())).unwrap();
    assert_ne!(fs::metadata(&path).unwrap().ino(), before.ino());
    assert_eq!(stat(&path).unwrap().mode, "0600");
    let backup = Path::new(saved["backup_path"].as_str().unwrap());
    assert_eq!(backup.parent().unwrap(), dir.0.join("backups/files"));
    assert!(backup.to_str().unwrap().ends_with("-config.bak"));
    assert_eq!(fs::read(backup).unwrap(), b"abc");
    rejected(
        save("stale", Some(text.sha256)),
        StatusCode::CONFLICT,
        "file_conflict",
    );
    assert_eq!(read(&path).unwrap().content, "新内容");
    assert_eq!(fs::read_dir(backup.parent().unwrap()).unwrap().count(), 1);
    let base = read(&path).unwrap().sha256;
    fs::remove_file(&path).unwrap();
    rejected(save("stale", Some(base)), StatusCode::CONFLICT, "file_conflict");
    assert!(!Path::new(&path).exists());
}

#[test]
fn dangerous_actions_require_explicit_confirmation_before_io() {
    let dir = Temp::new();
    let path = dir.path("safe");
    for value in [None, Some(false)] {
        let mut payload = json!({"path":path, "content":"data", "from":path, "to":dir.path("other"),
            "items":[], "sources":[path], "dest_dir":dir.path("")});
        if let Some(flag) = value {
            payload["confirm"] = json!(flag);
        }
        let denied = StatusCode::BAD_REQUEST;
        rejected(
            write(serde_json::from_value(payload.clone()).unwrap(), &dir.0),
            denied,
            "confirm_required",
        );
        rejected(
            rename(serde_json::from_value(payload.clone()).unwrap()),
            denied,
            "confirm_required",
        );
        rejected(
            delete(serde_json::from_value(payload.clone()).unwrap()),
            denied,
            "confirm_required",
        );
        for op in [Transfer::Copy, Transfer::Move] {
            rejected(
                transfer(serde_json::from_value(payload.clone()).unwrap(), op),
                denied,
                "confirm_required",
            );
        }
    }
    assert!(!Path::new(&path).exists());
}

#[test]
fn mkdir_requires_parent_and_rename_never_overwrites() {
    let dir = Temp::new();
    rejected(
        mkdir(&dir.path("missing/sub")),
        StatusCode::NOT_FOUND,
        "parent_not_found",
    );
    let from = dir.path("from");
    let to = dir.path("to");
    mkdir(&from).unwrap();
    symlink("missing", &to).unwrap();
    let request = || RenameBody {
        from: from.clone(),
        to: to.clone(),
        confirm: true,
    };
    rejected(rename(request()), StatusCode::CONFLICT, "target_exists");
    assert_eq!(fs::read_link(&to).unwrap(), Path::new("missing"));
    fs::remove_file(&to).unwrap();
    rename(request()).unwrap();
    assert!(Path::new(&to).is_dir());
    assert!(!Path::new(&from).exists());
}

fn deletion(paths: Vec<String>, recursive: bool) -> DeleteBody {
    let plan = delete_plan(paths).unwrap();
    let mut json = serde_json::to_value(plan).unwrap();
    json["recursive"] = json!(recursive);
    json["confirm"] = json!(true);
    serde_json::from_value(json).unwrap()
}

#[test]
fn every_stamp_component_must_match_or_nothing_is_deleted() {
    let dir = Temp::new();
    let path = dir.path("victim");
    let other = dir.path("first");
    fs::write(&path, "abc").unwrap();
    fs::write(&other, "xyz").unwrap();
    let stamp = Stamp::from(&fs::symlink_metadata(&path).unwrap());
    for changed in [
        Stamp {
            dev: stamp.dev ^ 1,
            ..stamp
        },
        Stamp {
            ino: stamp.ino ^ 1,
            ..stamp
        },
        Stamp {
            size: stamp.size + 1,
            ..stamp
        },
        Stamp {
            mtime_ms: stamp.mtime_ms + 1,
            ..stamp
        },
    ] {
        let mut req = deletion(vec![other.clone(), path.clone()], false);
        req.items[1].stamp = changed;
        let err = rejected(delete(req), StatusCode::CONFLICT, "file_changed");
        assert!(matches!(err, AppError::Api { detail: Some(d), .. } if d["path"] == path));
        assert!(Path::new(&other).exists() && Path::new(&path).exists());
    }
    let req = deletion(vec![path.clone()], false);
    fs::remove_file(&path).unwrap();
    rejected(delete(req), StatusCode::CONFLICT, "file_changed");
    let missing = delete_plan(vec![path]).unwrap();
    assert!(!missing.items[0].exists);
}

#[test]
fn recursive_deletion_checks_directory_and_does_not_follow_links() {
    let dir = Temp::new();
    let tree = dir.path("tree");
    let link = dir.path("link");
    mkdir(&tree).unwrap();
    fs::write(dir.path("tree/f"), "keep").unwrap();
    symlink(&tree, &link).unwrap();
    delete(deletion(vec![link.clone()], false)).unwrap();
    assert!(lstat(Path::new(&link)).unwrap().is_none());
    rejected(
        delete(deletion(vec![tree.clone()], false)),
        StatusCode::BAD_REQUEST,
        "is_directory",
    );
    assert_eq!(fs::read(dir.path("tree/f")).unwrap(), b"keep");
    delete(deletion(vec![tree.clone()], true)).unwrap();
    assert!(!Path::new(&tree).exists());
}

fn batch(sources: Vec<String>, dest_dir: String) -> TransferBody {
    TransferBody {
        sources,
        dest_dir,
        confirm: true,
    }
}

#[test]
fn transfer_preflights_all_targets_and_duplicate_basenames() {
    let dir = Temp::new();
    mkdir(&dir.path("out")).unwrap();
    mkdir(&dir.path("sub")).unwrap();
    for f in ["a", "b", "sub/a", "out/b"] {
        fs::write(dir.path(f), f).unwrap();
    }
    for op in [Transfer::Copy, Transfer::Move] {
        for last in ["b", "sub/a"] {
            let req = batch(vec![dir.path("a"), dir.path(last)], dir.path("out"));
            rejected(transfer(req, op), StatusCode::CONFLICT, "target_exists");
            assert_eq!(fs::read(dir.path("a")).unwrap(), b"a");
            assert!(!dir.0.join("out/a").exists());
            assert_eq!(fs::read(dir.path("out/b")).unwrap(), b"out/b");
        }
        rejected(
            transfer(batch(vec![dir.path("a")], dir.path("b")), op),
            StatusCode::BAD_REQUEST,
            "not_directory",
        );
        rejected(
            transfer(batch(vec![dir.path("a")], dir.path("missing")), op),
            StatusCode::NOT_FOUND,
            "file_not_found",
        );
    }
    let exdev = move_error(io::Error::from_raw_os_error(18));
    assert_eq!(
        (exdev.status(), exdev.code()),
        (StatusCode::BAD_REQUEST, "cross_device_move")
    );
}

#[test]
fn recursive_copy_preserves_links_and_move_removes_source() {
    let dir = Temp::new();
    for name in ["tree", "tree/sub", "out", "dest"] {
        mkdir(&dir.path(name)).unwrap();
    }
    fs::write(dir.path("tree/sub/file"), b"data").unwrap();
    symlink("..", dir.path("tree/sub/parent")).unwrap();
    symlink("tree/sub", dir.path("alias")).unwrap();
    let req = batch(vec![dir.path("tree")], dir.path("alias"));
    rejected(
        transfer(req, Transfer::Copy),
        StatusCode::BAD_REQUEST,
        "invalid_destination",
    );
    transfer(
        batch(vec![dir.path("tree")], dir.path("out")),
        Transfer::Copy,
    )
    .unwrap();
    assert_eq!(
        fs::read_link(dir.path("out/tree/sub/parent")).unwrap(),
        Path::new("..")
    );
    transfer(
        batch(vec![dir.path("out/tree")], dir.path("dest")),
        Transfer::Move,
    )
    .unwrap();
    assert!(!dir.0.join("out/tree").exists());
    assert_eq!(fs::read(dir.path("dest/tree/sub/file")).unwrap(), b"data");
}

#[test]
fn failed_recursive_copy_leaves_no_destination_tree() {
    let dir = Temp::new();
    mkdir(&dir.path("tree")).unwrap();
    mkdir(&dir.path("out")).unwrap();
    fs::write(dir.path("tree/file"), b"data").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(dir.path("tree/socket")).unwrap();
    rejected(
        transfer(batch(vec![dir.path("tree")], dir.path("out")), Transfer::Copy),
        StatusCode::BAD_REQUEST,
        "not_regular_file",
    );
    assert_eq!(fs::read_dir(dir.path("out")).unwrap().count(), 0);
    assert_eq!(fs::read(dir.path("tree/file")).unwrap(), b"data");
}

#[test]
fn tar_header_has_valid_checksum_and_extended_size() {
    let dir = Temp::new();
    let meta = fs::metadata(&dir.0).unwrap();
    let mut header = tar_header(b"file", &meta, b'0', 513, b"");
    assert_eq!(&header[..5], b"file\0");
    assert_eq!(&header[124..136], b"00000001001\0");
    assert_eq!(&header[257..265], b"ustar\x0000");
    assert_eq!(&header[154..156], b"\0 ");
    let actual = usize::from_str_radix(std::str::from_utf8(&header[148..154]).unwrap(), 8).unwrap();
    header[148..156].fill(b' ');
    assert_eq!(header.iter().map(|b| *b as usize).sum::<usize>(), actual);
    let large = tar_header(b"file", &meta, b'0', 1 << 33, b"");
    assert_eq!(large[124], 0x80);
    assert_eq!(&large[128..136], &(1u64 << 33).to_be_bytes());
}

#[test]
fn archive_includes_directories_long_names_links_and_end_blocks() {
    let dir = Temp::new();
    let name = "界".repeat(40);
    mkdir(&dir.path("d")).unwrap();
    fs::write(dir.path(&format!("d/{name}")), [7; 513]).unwrap();
    symlink("d", dir.path("link")).unwrap();
    let mut bytes = Vec::new();
    archive(vec![dir.path("d"), dir.path("link")])
        .unwrap()
        .write(&mut bytes)
        .unwrap();
    let mut tar = Vec::new();
    GzDecoder::new(&bytes[..]).read_to_end(&mut tar).unwrap();
    assert_eq!(&tar[..2], b"d\0");
    assert_eq!(tar[156], b'5');
    assert_eq!(tar[512 + 156], b'L');
    let relative = format!("d/{name}\0");
    assert_eq!(&tar[1024..1024 + relative.len()], relative.as_bytes());
    assert_eq!(tar[1536 + 156], b'0');
    assert_eq!(&tar[2048..2561], &[7; 513]);
    assert_eq!(&tar[2561..3072], &[0; 511]);
    assert_eq!(&tar[3072..3077], b"link\0");
    assert_eq!(&tar[3072 + 156..3072 + 159], b"2d\0");
    assert_eq!(&tar[3584..], &[0; 1024]);
}

async fn state(dir: &Temp) -> AppState {
    let db = Db::open(Path::new(":memory:")).unwrap();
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
    let mut cfg = Config::default();
    cfg.storage.db_path = dir.0.join("state.db");
    let state = AppState::new(cfg, dir.0.join("zaook.toml"), db, MetricsHub::new())
        .await
        .unwrap();
    state
        .modules
        .change(&state, "files", crate::modules::Change::Enable)
        .await
        .unwrap();
    state
}

fn request(method: &str, uri: &str, data: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, "Bearer session")
        .header("x-real-ip", "192.0.2.1")
        .body(Body::from(data.to_string()))
        .unwrap()
}

async fn json_response(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap()
}

#[tokio::test]
async fn authenticated_handlers_enforce_csrf_and_audit_success_and_failure() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let path = dir.path("private");
    let mut anonymous = request("GET", "/?path=/", Value::Null);
    anonymous.headers_mut().remove(header::AUTHORIZATION);
    let resp = Handler::call(api::list_files, anonymous, state.clone()).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let mut cookie = request("POST", "/", json!({"path": path}));
    cookie.headers_mut().remove(header::AUTHORIZATION);
    cookie
        .headers_mut()
        .insert(header::COOKIE, "zaook_session=session".parse().unwrap());
    let resp = Handler::call(api::mkdir_file, cookie, state.clone()).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let mut payload = json!({"path":path, "content":"never log file content"});
    let resp = Handler::call(
        api::write_file,
        request("PUT", "/", payload.clone()),
        state.clone(),
    )
    .await;
    let error = json_response(resp, StatusCode::BAD_REQUEST).await;
    assert_eq!(error["error"]["code"], "confirm_required");
    assert!(error["error"]["message"].as_str().unwrap().contains("确认"));
    payload["confirm"] = json!(true);
    let resp = Handler::call(api::write_file, request("PUT", "/", payload), state.clone()).await;
    assert_eq!(
        json_response(resp, StatusCode::OK).await["data"]["ok"],
        true
    );
    let (audit, total) = state
        .db
        .list_audit(1, 10, Some("files.write".into()))
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(audit[0].actor, "admin");
    assert_eq!(audit[0].ip, "192.0.2.1");
    assert_eq!(audit[0].target, path);
    assert_eq!(audit[0].result, "success");
    assert!(!audit[0].detail.contains("never log"));
    assert_eq!(audit[1].result, "failure");
    assert!(audit[1].detail.contains("confirm_required"));

    let mut plan = serde_json::to_value(delete_plan(vec![path.clone()]).unwrap()).unwrap();
    plan["confirm"] = json!(true);
    fs::write(&path, "changed").unwrap();
    let resp = Handler::call(api::delete_files, request("POST", "/", plan), state.clone()).await;
    let error = json_response(resp, StatusCode::CONFLICT).await;
    assert_eq!(error["error"]["detail"]["path"], path);
    let (audit, _) = state
        .db
        .list_audit(1, 10, Some("files.delete".into()))
        .await
        .unwrap();
    let detail: Value = serde_json::from_str(&audit[0].detail).unwrap();
    assert_eq!(detail["path"], path);
    assert_eq!(detail["count"], 1);
}

#[tokio::test]
async fn download_stream_encodes_filename_and_returns_json_for_missing_or_directory() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let data = vec![0xab; 180_000];
    fs::write(dir.path("文 a.txt"), &data).unwrap();
    let uri = format!("/?path={}/%E6%96%87%20a.txt", dir.0.display());
    let resp = Handler::call(
        api::download_file,
        request("GET", &uri, Value::Null),
        state.clone(),
    )
    .await;
    assert_eq!(
        resp.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        resp.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''%E6%96%87%20a.txt"
    );
    assert_eq!(
        &to_bytes(resp.into_body(), data.len()).await.unwrap()[..],
        &data
    );
    for path in [dir.path(""), dir.path("missing")] {
        let req = request("GET", &format!("/?path={path}"), Value::Null);
        let resp = Handler::call(api::download_file, req, state.clone()).await;
        assert_eq!(
            json_response(resp, StatusCode::NOT_FOUND).await["error"]["code"],
            "file_not_found"
        );
    }
}

#[tokio::test]
async fn archive_stream_validates_before_headers_and_finishes_gzip() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let path = dir.path("file");
    fs::write(&path, "abc").unwrap();
    let bad = request("POST", "/", json!({"paths":[path, "relative"]}));
    let resp = Handler::call(api::archive_files, bad, state.clone()).await;
    assert_eq!(
        json_response(resp, StatusCode::BAD_REQUEST).await["error"]["code"],
        "invalid_path"
    );
    let good = request("POST", "/", json!({"paths":[path]}));
    let resp = Handler::call(api::archive_files, good, state).await;
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "application/gzip");
    let bytes = to_bytes(resp.into_body(), 4096).await.unwrap();
    let mut tar = Vec::new();
    GzDecoder::new(&bytes[..]).read_to_end(&mut tar).unwrap();
    assert_eq!(&tar[..5], b"file\0");
    assert_eq!(&tar[512..515], b"abc");
    assert_eq!(&tar[1024..], &[0; 1024]);
}

// 在回环端口运行完整 Router，经过模块守卫、Cookie 鉴权和实际请求体提取。
const COOKIE_CSRF: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";

async fn serve(state: &AppState) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router =
        crate::api_router(state.clone()).layer(tower_http::compression::CompressionLayer::new());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

async fn send_raw(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &[u8],
    status: u16,
) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "{method} /api/v1{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{response}"
    );
    response
}

async fn send(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &[u8],
    status: u16,
) -> Value {
    let response = send_raw(addr, method, path, headers, body, status).await;
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn new_file_is_exclusive_and_audited_without_confirmation() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let addr = serve(&state).await;
    let path = dir.path("new");
    let uri = "/files/new-file";
    let data = json!({"path":path}).to_string();
    send(addr, "POST", uri, "", data.as_bytes(), 401).await;
    send(
        addr,
        "POST",
        uri,
        "Cookie: zaook_session=session\r\n",
        data.as_bytes(),
        403,
    )
    .await;
    let response = send(addr, "POST", uri, COOKIE_CSRF, data.as_bytes(), 200).await;
    assert_eq!(response, json!({"data":{"path":path, "size":0}}));
    assert!(fs::read(&path).unwrap().is_empty());
    let (logs, total) = state
        .db
        .list_audit(1, 10, Some("files.new_file".into()))
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(logs[0].target, path);
    assert_eq!(logs[0].detail, "{}");

    fs::write(&path, "original").unwrap();
    for confirm in [false, true] {
        let data = json!({"path":path, "confirm":confirm}).to_string();
        let response = send(addr, "POST", uri, COOKIE_CSRF, data.as_bytes(), 409).await;
        assert_eq!(response["error"]["code"], "target_exists");
    }
    assert_eq!(fs::read(&path).unwrap(), b"original");
    symlink("absent", dir.path("link")).unwrap();
    for existing in [dir.path("link"), dir.0.display().to_string()] {
        rejected(new_file(&existing), StatusCode::CONFLICT, "target_exists");
    }
    rejected(
        new_file(&dir.path("absent/new")),
        StatusCode::NOT_FOUND,
        "parent_not_found",
    );
    rejected(
        new_file(&dir.path("new/other")),
        StatusCode::BAD_REQUEST,
        "not_directory",
    );
    for raw in ["relative", "/a\0b"] {
        rejected(new_file(raw), StatusCode::BAD_REQUEST, "invalid_path");
    }
    for name in ["unused/", "unused/.", "unused/..", &"x".repeat(256)] {
        rejected(
            new_file(&dir.path(name)),
            StatusCode::BAD_REQUEST,
            "invalid_name",
        );
    }
    assert!(!dir.0.join("unused").exists());
}

#[tokio::test]
async fn upload_route_checks_cookies_csrf_body_limit_and_audit() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let addr = serve(&state).await;
    let path = dir.path("upload");
    let uri = format!("/files/upload?path={path}&confirm=true");
    fs::write(&path, b"old").unwrap();

    send(addr, "PUT", &uri, "", b"abc", 401).await;
    send(
        addr,
        "PUT",
        &uri,
        "Cookie: zaook_session=session\r\n",
        b"abc",
        403,
    )
    .await;
    assert_eq!(fs::read(&path).unwrap(), b"old");
    let response = send(addr, "PUT", &uri, COOKIE_CSRF, b"abc", 200).await;
    let hash = sha256_hex("abc");
    assert_eq!(
        response,
        json!({"data": {"path":path, "size":3, "sha256":hash}})
    );
    assert_eq!(fs::read(&path).unwrap(), b"abc");
    let (logs, total) = state
        .db
        .list_audit(1, 10, Some("files.upload".into()))
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(logs[0].actor, "admin");
    assert_eq!(logs[0].target, path);
    assert_eq!(logs[0].result, "success");
    assert_eq!(
        serde_json::from_str::<Value>(&logs[0].detail).unwrap(),
        json!({"size":3, "sha256":hash})
    );

    let no_confirm = format!("/files/upload?path={path}");
    let denied = send(addr, "PUT", &no_confirm, COOKIE_CSRF, b"x", 400).await;
    assert_eq!(denied["error"]["code"], "confirm_required");
    let large = vec![0xa5; 2 * 1024 * 1024 + 1];
    let response = send(addr, "PUT", &uri, COOKIE_CSRF, &large, 200).await;
    assert_eq!(response["data"]["size"], large.len());
    assert_eq!(fs::read(&path).unwrap(), large);
}

#[tokio::test]
async fn upload_stream_hashes_chunks_and_cleans_failed_replacements() {
    use axum::body::Bytes;
    use futures_util::stream::iter;

    let dir = Temp::new();
    let mut query = UploadQuery {
        path: dir.path("payload"),
        confirm: false,
    };
    let chunks = || {
        iter([
            Ok::<_, ()>(Bytes::from_static(b"a")),
            Ok(Bytes::from_static(b"bc")),
        ])
    };
    let empty = upload(&query, iter([] as [Result<Bytes, ()>; 0]), 3)
        .await
        .unwrap();
    assert_eq!(empty.size, 0);
    assert_eq!(empty.sha256, sha256_hex(""));
    assert!(fs::read(&query.path).unwrap().is_empty());
    let inode = fs::metadata(&query.path).unwrap().ino();
    rejected(
        upload(&query, chunks(), 3).await,
        StatusCode::BAD_REQUEST,
        "confirm_required",
    );
    query.confirm = true;
    let saved = upload(&query, chunks(), 3).await.unwrap();
    assert_eq!(saved.sha256, sha256_hex("abc"));
    assert_eq!(saved.size, 3);
    assert_ne!(fs::metadata(&query.path).unwrap().ino(), inode);
    assert_eq!(stat(&query.path).unwrap().mode, "0644");
    rejected(
        upload(&query, chunks(), 2).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "file_too_large",
    );
    let broken = iter([Ok(Bytes::from_static(b"x")), Err(())]);
    rejected(
        upload(&query, broken, 3).await,
        StatusCode::BAD_REQUEST,
        "file_io_error",
    );
    assert_eq!(fs::read(&query.path).unwrap(), b"abc");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn upload_rejects_non_file_targets_and_missing_parents() {
    let dir = Temp::new();
    fs::write(dir.path("file"), b"old").unwrap();
    symlink("file", dir.path("link")).unwrap();
    for (path, code) in [
        ("relative".to_owned(), "invalid_path"),
        (dir.path("bad\0name"), "invalid_path"),
        (dir.path("missing/"), "invalid_path"),
        (dir.path("file/."), "invalid_path"),
        (dir.path(""), "is_directory"),
        (dir.path("file/name"), "not_directory"),
        (dir.path("missing/name"), "parent_not_found"),
        (dir.path("link"), "not_regular_file"),
    ] {
        let status = if code == "parent_not_found" {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        };
        let query = UploadQuery {
            path,
            confirm: true,
        };
        rejected(
            upload(&query, Body::empty().into_data_stream(), 1).await,
            status,
            code,
        );
    }
    assert!(!dir.0.join("missing").exists());
    assert_eq!(fs::read(dir.path("file")).unwrap(), b"old");
}

#[tokio::test]
async fn upload_rejects_a_replaced_target_after_confirmation() {
    let dir = Temp::new();
    let query = UploadQuery {
        path: dir.path("payload"),
        confirm: true,
    };
    fs::write(&query.path, "before").unwrap();
    let stream = futures_util::stream::once(async {
        let replacement = dir.path("replacement");
        fs::write(&replacement, "concurrent").unwrap();
        fs::rename(replacement, &query.path).unwrap();
        Ok::<_, ()>(axum::body::Bytes::from_static(b"upload"))
    });
    rejected(
        upload(&query, stream, 10).await,
        StatusCode::CONFLICT,
        "file_conflict",
    );
    assert_eq!(fs::read(&query.path).unwrap(), b"concurrent");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn upload_does_not_overwrite_a_file_created_mid_stream() {
    let dir = Temp::new();
    let query = UploadQuery {
        path: dir.path("race"),
        confirm: false,
    };
    let stream = futures_util::stream::once(async {
        let temp = fs::read_dir(&dir.0).unwrap().next().unwrap().unwrap();
        assert!(
            temp.file_name()
                .to_string_lossy()
                .starts_with(".race.zaook-upload-")
        );
        assert_eq!(temp.metadata().unwrap().mode() & 0o777, 0o600);
        fs::write(&query.path, "other").unwrap();
        Ok::<_, ()>(axum::body::Bytes::from_static(b"upload"))
    });
    rejected(
        upload(&query, stream, 10).await,
        StatusCode::CONFLICT,
        "target_exists",
    );
    assert_eq!(fs::read(&query.path).unwrap(), b"other");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}
