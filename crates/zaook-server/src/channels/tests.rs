use super::*;
use crate::{
    events::{NewEvent, push},
    hub_common::{request_json, spawn_test_app},
};

const TOKEN: &str = "123456789:abcdefghijklmnopqrstuv";

fn input() -> Input {
    serde_json::from_value(
        json!({"kind":"telegram", "name":"值班群", "target":"-987654321","token":TOKEN}),
    )
    .unwrap()
}

#[tokio::test]
async fn consent_is_owner_event_content_and_configuration_bound_and_single_use() {
    let dir = std::env::temp_dir().join(format!("zaook-channels-{}", random_hex(12)));
    let db = Db::open(&dir.join("panel.db")).unwrap();
    let owner = db.create_user("owner".into(), "!".into(), 1).await.unwrap();
    let other = db.create_user("other".into(), "!".into(), 1).await.unwrap();
    let id = save(&db, owner, None, input()).await.unwrap();
    let other_id = save(&db, other, None, input()).await.unwrap();
    assert!(save(&db, other, Some(id), input()).await.is_err());
    let mut event = NewEvent::new(owner, "alert", "<@everyone> 告警", "warning");
    event.detail = "PRIVATE-DETAIL".into();
    push(&db, event).await.unwrap();
    push(&db, NewEvent::new(owner, "alert", "另一条", "info"))
        .await
        .unwrap();
    let event_id = db
        .with_conn(move |conn| {
            let encrypted: String = conn.query_row(
                "SELECT config_enc FROM hub_channels WHERE id=?1",
                [id],
                |r| r.get(0),
            )?;
            assert!(
                encrypted.starts_with("v1:")
                    && !encrypted.contains(TOKEN)
                    && !encrypted.contains("-987654321")
            );
            Ok(conn.query_row(
                "SELECT MIN(id) FROM hub_events WHERE user_id=?1",
                [owner],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(prepare(&db, other, id, event_id).await.is_err());
    assert!(prepare(&db, other, other_id, event_id).await.is_err());
    let preview = prepare(&db, owner, id, event_id).await.unwrap();
    assert_eq!(
        preview["text"],
        format!("Zaook · 警告 · #{event_id}\n＜＠everyone＞ 告警")
    );
    assert!(
        !preview.to_string().contains(TOKEN) && !preview.to_string().contains("PRIVATE-DETAIL")
    );
    let consent = |preview: &Value| Approval {
        event_id,
        approved: true,
        ticket: preview["ticket"].as_str().unwrap().to_owned(),
    };
    assert!(
        claim(
            &db,
            owner,
            id,
            Approval {
                approved: false,
                ..consent(&preview)
            }
        )
        .await
        .is_err()
    );
    assert!(
        claim(
            &db,
            owner,
            id,
            Approval {
                event_id: event_id + 1,
                ..consent(&preview)
            }
        )
        .await
        .is_err()
    );
    assert!(claim(&db, other, id, consent(&preview)).await.is_err());
    let newer = prepare(&db, owner, id, event_id).await.unwrap();
    assert!(claim(&db, owner, id, consent(&preview)).await.is_err());
    let (a, b) = tokio::join!(
        claim(&db, owner, id, consent(&newer)),
        claim(&db, owner, id, consent(&newer))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let before_rotation = prepare(&db, owner, id, event_id).await.unwrap();
    save(&db, owner, Some(id), input()).await.unwrap();
    assert!(
        claim(&db, owner, id, consent(&before_rotation))
            .await
            .is_err()
    );
    let before_change = prepare(&db, owner, id, event_id).await.unwrap();
    db.with_conn(move |conn| {
        conn.execute(
            "UPDATE hub_events SET title='changed' WHERE id=?1",
            [event_id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        claim(&db, owner, id, consent(&before_change))
            .await
            .is_err()
    );
    let expired = prepare(&db, owner, id, event_id).await.unwrap();
    db.with_conn(move |conn| {
        conn.execute("UPDATE hub_channels SET preview_until=0 WHERE id=?1", [id])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(claim(&db, owner, id, consent(&expired)).await.is_err());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn channel_manager_without_inbox_permission_cannot_preview_or_send() {
    let dir = std::env::temp_dir().join(format!("zaook-channels-{}", random_hex(12)));
    let db = Db::open(&dir.join("panel.db")).unwrap();
    let now = now_unix();
    db.create_role(
        "channels".into(),
        String::new(),
        r#"["connections.read","connections.manage"]"#.into(),
        now,
    )
    .await
    .unwrap();
    let owner = db
        .create_user_with_role("manager".into(), "!".into(), "channels", now)
        .await
        .unwrap();
    db.create_session(
        owner,
        sha256_hex("channel-session"),
        "csrf".into(),
        "127.0.0.1".into(),
        "channels-test".into(),
        now,
        now + 3600,
    )
    .await
    .unwrap();
    let id = save(&db, owner, None, input()).await.unwrap();
    let (_, addr) = spawn_test_app(db, "zaook.toml", dir.join("panel.db")).await;
    let auth = "Cookie: zaook_session=channel-session\r\nX-CSRF-Token: csrf\r\n";
    let data = request_json(addr, "GET", "/connections/channels", auth, "", 200).await;
    assert_eq!(data["data"]["items"][0]["name"], "值班群");
    assert_eq!(data["data"]["can_manage"], true);
    assert_eq!(data["data"]["can_read_events"], false);
    assert!(
        !data.to_string().contains(TOKEN)
            && !data.to_string().contains("-987654321")
            && !data.to_string().contains("v1:")
    );
    for path in ["preview", "send"] {
        let response = request_json(
            addr,
            "POST",
            &format!("/connections/channels/{id}/{path}"),
            auth,
            r#"{"event_id":1}"#,
            403,
        )
        .await;
        assert_eq!(response["error"]["code"], "events_forbidden");
    }
    let deleted = request_json(
        addr,
        "DELETE",
        &format!("/connections/channels/{id}"),
        auth,
        "",
        200,
    )
    .await;
    assert_eq!(deleted["data"]["id"], id);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn readonly_viewer_cannot_discover_github_tools_or_replace_config() {
    let dir = std::env::temp_dir().join(format!("zaook-channels-{}", random_hex(12)));
    let db = Db::open(&dir.join("panel.db")).unwrap();
    let now = now_unix();
    db.create_role(
        "channel-reader".into(),
        String::new(),
        r#"["connections.read"]"#.into(),
        now,
    )
    .await
    .unwrap();
    let reader = db
        .create_user_with_role("reader".into(), "!".into(), "channel-reader", now)
        .await
        .unwrap();
    db.create_session(
        reader,
        sha256_hex("readonly-session"),
        "csrf".into(),
        "127.0.0.1".into(),
        "channels-test".into(),
        now,
        now + 3600,
    )
    .await
    .unwrap();
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let config: Input =
        serde_json::from_value(json!({"kind":"github","name":"ci","token":token})).unwrap();
    let id = save(&db, reader, None, config).await.unwrap();
    let (_, addr) = spawn_test_app(db, "zaook.toml", dir.join("panel.db")).await;
    let auth = "Cookie: zaook_session=readonly-session\r\nX-CSRF-Token: csrf\r\n";
    let list = request_json(addr, "GET", "/connections/channels", auth, "", 200).await;
    assert_eq!(list["data"]["can_manage"], false);
    assert_eq!(list["data"]["items"][0]["kind"], "github");
    assert!(!list.to_string().contains(token));
    for (method, path, body) in [
        (
            "POST",
            format!("/connections/channels/{id}/github-tools"),
            "{}".to_string(),
        ),
        (
            "PUT",
            format!("/connections/channels/{id}"),
            json!({"kind":"github","name":"hijack","token":token}).to_string(),
        ),
        (
            "DELETE",
            format!("/connections/channels/{id}"),
            String::new(),
        ),
    ] {
        let response = request_json(addr, method, &path, auth, &body, 403).await;
        assert_eq!(response["error"]["code"], "forbidden");
    }
    let _ = std::fs::remove_dir_all(dir);
}
