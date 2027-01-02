use super::*;

fn rename_all(value: Value) -> Result<BatchRenamed, AppError> {
    crate::files::batch_rename(serde_json::from_value(value).unwrap())
}

#[tokio::test]
async fn batch_route_authenticates_and_audits_only_completed_renames_in_count() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let addr = serve(&state).await;
    let uri = "/files/batch-rename";
    fs::write(dir.path("a"), "one").unwrap();
    fs::write(dir.path("b"), "two").unwrap();
    mkdir(&dir.path("sub")).unwrap();
    let body = json!({"items":[
        {"path":dir.path("a"),"name":"new"},
        {"path":dir.path("b"),"name":"b"},
        {"path":dir.path("sub"),"name":"folder"}
    ],"confirm":true})
    .to_string();
    send(addr, "POST", uri, "", body.as_bytes(), 401).await;
    send(
        addr,
        "POST",
        uri,
        "Cookie: zaook_session=session\r\n",
        body.as_bytes(),
        403,
    )
    .await;
    let result = send(addr, "POST", uri, COOKIE_CSRF, body.as_bytes(), 200).await;
    assert_eq!(
        result,
        json!({"data":{"renamed":2,"items":[
            {"from":dir.path("a"),"to":dir.path("new")},
            {"from":dir.path("sub"),"to":dir.path("folder")}
        ]}})
    );
    assert_eq!(fs::read(dir.path("new")).unwrap(), b"one");
    assert_eq!(fs::read(dir.path("b")).unwrap(), b"two");
    assert!(dir.0.join("folder").is_dir());
    assert!(!dir.0.join("a").exists());
    assert!(!dir.0.join("sub").exists());
    let (logs, total) = state
        .db
        .list_audit(1, 10, Some("files.batch_rename".into()))
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(logs[0].result, "success");
    assert_eq!(
        serde_json::from_str::<Value>(&logs[0].detail).unwrap(),
        json!({"count":2})
    );
}

#[test]
fn preflight_rejects_every_invalid_item_before_first_change() {
    let dir = Temp::new();
    fs::write(dir.path("a"), "one").unwrap();
    fs::write(dir.path("b"), "two").unwrap();
    mkdir(&dir.path("sub")).unwrap();
    symlink("missing", dir.path("link")).unwrap();
    let first = json!({"path":dir.path("a"),"name":"new"});
    let check = |path: &str, name: &str, status, code: &str| {
        rejected(
            rename_all(json!({"confirm":true,"items":[first,{"path":path,"name":name}]})),
            status,
            code,
        );
        assert_eq!(fs::read(dir.path("a")).unwrap(), b"one");
        assert_eq!(fs::read(dir.path("b")).unwrap(), b"two");
        assert!(!dir.0.join("new").exists());
    };
    for name in ["", ".", "..", "a/b", "x\0y"] {
        check(
            &dir.path("b"),
            name,
            StatusCode::BAD_REQUEST,
            "invalid_name",
        );
    }
    for name in ["a", "sub", "link", "new"] {
        check(&dir.path("b"), name, StatusCode::CONFLICT, "target_exists");
    }
    check(
        &dir.path("sub/../b"),
        "new",
        StatusCode::CONFLICT,
        "target_exists",
    );
    for name in ["twice", "a"] {
        check(
            &dir.path("sub/../a"),
            name,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    check(
        &dir.path("link"),
        "other",
        StatusCode::BAD_REQUEST,
        "invalid_source",
    );
    check(
        &dir.path("missing"),
        "other",
        StatusCode::NOT_FOUND,
        "file_not_found",
    );
    check("relative", "other", StatusCode::BAD_REQUEST, "invalid_path");
    for value in [
        json!({"items":[first]}),
        json!({"items":[first],"confirm":false}),
        json!({"items":[first],"confirm":"true"}),
    ] {
        rejected(
            rename_all(value),
            StatusCode::BAD_REQUEST,
            "confirm_required",
        );
    }
    for items in [vec![], vec![first; 501]] {
        rejected(
            rename_all(json!({"items":items,"confirm":true})),
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    assert_eq!(fs::read(dir.path("a")).unwrap(), b"one");
}

#[test]
fn renamed_parent_does_not_invalidate_child_operation() {
    let dir = Temp::new();
    mkdir(&dir.path("folder")).unwrap();
    fs::write(dir.path("folder/old"), "abc").unwrap();
    let result = rename_all(json!({"confirm":true,"items":[
        {"path":dir.path("folder"),"name":"moved"},
        {"path":dir.path("folder/old"),"name":"new"}
    ]}))
    .unwrap();
    assert_eq!(result.renamed, 2);
    assert_eq!(fs::read(dir.path("moved/new")).unwrap(), b"abc");
}
