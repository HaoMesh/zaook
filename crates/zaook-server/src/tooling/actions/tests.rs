use super::*;
use crate::{config::Config, db::Db, hub::user_access, mailagg::fixtures, metrics::MetricsHub};
use serde_json::json;

fn message() -> Value {
    json!({
        "account_id":"001", "to_addrs":"one@example.com; two@example.com",
        "bcc_addrs":"hidden@example.com", "subject":"审批标题", "body_text":"  第一行\n保留空白  "
    })
}

#[test]
fn ambiguous_or_extra_inputs_never_become_a_plan() {
    for id in [
        json!(1),
        json!("0"),
        json!("-1"),
        json!("+1"),
        json!("1\n"),
        json!("9223372036854775808"),
    ] {
        assert!(plan("certificate.renew", &json!({"certificate_id": id})).is_err());
    }
    assert!(
        plan(
            "certificate.renew",
            &json!({"certificate_id":"1", "force":"yes"})
        )
        .is_err()
    );
    for params in [
        json!({"app_id":"sys.nginx"}),
        json!({"app_id":"sys.nginx","variant_id":"apt","action":"install"}),
        json!({"app_id":"panel.docker","variant_id":"docker"}),
        json!({"app_id":"docker.gitea","variant_id":"apt"}),
        json!({"app_id":"sys.nginx; bash","variant_id":"apt"}),
    ] {
        assert!(plan("app.restart", &params).is_err());
    }
    let restart = |variant| {
        plan(
            "app.restart",
            &json!({"app_id":"sys.nginx","variant_id":variant}),
        )
        .unwrap()
    };
    assert_ne!(restart("apt").resource, restart("docker").resource);
    for (key, value) in [
        ("body_text", json!(" ")),
        ("subject", json!("hi\r\nCc: other@example.com")),
        ("to_addrs", json!("Only <other@example.com>")),
        ("to_addrs", json!(";")),
        ("bcc_addrs", json!(false)),
        ("cc_addrs", json!("bad")),
        ("attachments_json", json!("[]")),
        ("draft_id", json!("1")),
        ("_binding", json!("replay")),
        ("idempotency_key", json!("other")),
        ("undo_window_sec", json!("0")),
    ] {
        let mut params = message();
        params[key] = value;
        assert!(plan("mail.send", &params).is_err(), "{key}");
    }
}

async fn state(tag: &str) -> (AppState, Access, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "zaook-approved-{tag}-{}",
        crate::auth::random_hex(8)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = Config::default();
    cfg.storage.db_path = dir.join("zaook.db");
    let db = Db::open(std::path::Path::new(":memory:")).unwrap();
    let uid = db
        .create_user_with_role("actor".into(), "!".into(), "operator", 1)
        .await
        .unwrap();
    // 不启动 Router、真实发送 worker 或外部命令。
    let state = AppState::new(cfg, dir.join("zaook.toml"), db, MetricsHub::new())
        .await
        .unwrap();
    let access = user_access(&state, uid).await.unwrap();
    (state, access, dir)
}

#[tokio::test]
async fn approval_replay_preserves_plain_text_but_never_exposes_it_in_audit() {
    let (state, access, dir) = state("mail").await;
    let store = &state.mail_worker.service.store;
    let (mut config, _) = fixtures::fixture_account_inputs().remove(0);
    let account = store.create_account(&config, "").await.unwrap();
    let mut original = message();
    original["account_id"] = json!(format!("00{}", account.id));
    let mut request = plan("mail.send", &original).unwrap();
    assert!(execute(&access, &state, &request).await.is_err());
    bind(&access, &mut request).await.unwrap();
    assert!(bind(&access, &mut request).await.is_err());
    let replay = plan("mail.send", &request.params).unwrap();
    assert_eq!(request.params, replay.params);
    assert_eq!(request.summary, replay.summary);
    assert_eq!(request.resource, replay.resource);
    assert_eq!(replay.params["account_id"], account.id.to_string());
    let mut altered = replay.clone();
    altered.params["bcc_addrs"] = json!("other@example.com");
    assert!(execute(&access, &state, &altered).await.is_err());
    assert!(store.list_outbox(None).await.unwrap().is_empty());
    let queued = execute(&access, &state, &replay).await.unwrap();
    assert_eq!(queued.status, "succeeded");
    assert!(queued.summary.contains("尚未确认送达"));
    let items = store.list_outbox(None).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, "queued");
    let draft = store
        .get_draft(items[0].draft_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(draft.to_addrs, "one@example.com, two@example.com");
    assert_eq!(draft.bcc_addrs, "hidden@example.com");
    assert_eq!(draft.body_text, original["body_text"].as_str().unwrap());
    let (logs, count) = state
        .db
        .list_audit(1, 10, Some("mail.send".into()))
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(logs[0].actor, access.actor);
    let public = format!(
        "{} {} {:?} {:?}",
        request.summary, request.resource, queued, logs
    );
    for sensitive in [
        "@example.com",
        "审批标题",
        "第一行",
        &items[0].idempotency_key,
    ] {
        assert!(!public.contains(sensitive));
    }
    config.smtp_host = "changed.example.com".into();
    store
        .update_account(account.id, &config, None)
        .await
        .unwrap();
    assert!(execute(&access, &state, &replay).await.is_err());
    assert_eq!(store.list_outbox(None).await.unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn permission_scope_and_inventory_drift_are_checked_before_execution() {
    let (state, access, dir) = state("scopes").await;
    let uid = access.user_id;
    state.db.with_conn(move |conn| {
        conn.execute("INSERT INTO ssl_certificates (id,name,primary_domain,san_domains,subject,issuer,key_type,cert_pem,cert_path,key_path,valid_from,valid_to,source,created_at) VALUES (1,'demo','example.com','[]','','','RSA2048','original','demo/cert.pem','demo/key.pem',1,100,'selfsigned',1)", [])?;
        conn.execute("INSERT INTO user_resource_scopes (user_id,resource_type,resource_id,actions_json,created_at,updated_at) VALUES (?1,'service','other.service','[\"manage\"]',1,1)", [uid])?;
        Ok(())
    }).await.unwrap();
    let mut app = plan(
        "app.restart",
        &json!({"app_id":"sys.nginx","variant_id":"apt"}),
    )
    .unwrap();
    assert_eq!(
        bind(&access, &mut app).await.unwrap_err().status(),
        axum::http::StatusCode::FORBIDDEN
    );
    let mut cert = plan("certificate.renew", &json!({"certificate_id":"1"})).unwrap();
    bind(&access, &mut cert).await.unwrap();
    state
        .db
        .with_conn(|c| {
            c.execute(
                "UPDATE ssl_certificates SET cert_pem='replacement' WHERE id=1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        execute(&access, &state, &cert).await.unwrap_err().code(),
        "tool_binding_changed"
    );
    state.db.with_conn(move |c| {
        c.execute("INSERT INTO user_resource_scopes (user_id,resource_type,resource_id,actions_json,created_at,updated_at) VALUES (?1,'website','outside.example.com','[\"manage\"]',1,1)", [uid])?;
        Ok(())
    }).await.unwrap();
    assert_eq!(
        execute(&access, &state, &cert).await.unwrap_err().status(),
        axum::http::StatusCode::FORBIDDEN
    );
    state
        .db
        .update_user_role(uid, "viewer".into())
        .await
        .unwrap();
    assert!(execute(&access, &state, &cert).await.is_err());
    let _ = std::fs::remove_dir_all(dir);
}
