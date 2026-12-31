use super::*;
use crate::{
    db::Db,
    hub_common::{request_json, sha256_hex, spawn_test_app},
};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

const AUTH: &str = "Cookie: zaook_session=inventory-test\r\nX-CSRF-Token: csrf\r\n";

async fn setup(role: &str) -> (AppState, SocketAddr, PathBuf) {
    let dir = std::env::temp_dir().join(format!("zaook-inventory-{}", crate::auth::random_hex(8)));
    std::fs::create_dir(&dir).unwrap();
    let db = Db::open(Path::new(":memory:")).unwrap();
    let now = now_unix();
    let uid = db
        .create_user_with_role("primary".into(), "!".into(), role, now)
        .await
        .unwrap();
    db.create_user("other".into(), "!".into(), now)
        .await
        .unwrap();
    db.create_session(
        uid,
        sha256_hex("inventory-test"),
        "csrf".into(),
        "127.0.0.1".into(),
        "inventory".into(),
        now,
        now + 3600,
    )
    .await
    .unwrap();
    db.with_conn(|c| {c.execute("INSERT INTO module_states (id,enabled,updated_at) VALUES ('docker',0,1) ON CONFLICT(id) DO UPDATE SET enabled=0",[])?;Ok(())}).await.unwrap();
    let (state, addr) = spawn_test_app(db, "panel.toml", dir.join("db")).await;
    (state, addr, dir)
}

#[tokio::test]
async fn inventory_respects_domains_database_names_and_personal_ownership() {
    let (state, addr, dir) = setup("operator").await;
    state.db.with_conn(|c| {
        c.execute_batch(r#"
        INSERT INTO user_resource_scopes (user_id,resource_type,resource_id,actions_json,created_at,updated_at) VALUES
          (1,'website','example.org','["read"]',0,0),(1,'database','visible-db','["read"]',0,0);
        INSERT INTO websites(name,domains,kind,created_at,updated_at) VALUES
          ('allowed-site','["example.org"]','static',0,0), ('hidden-site','["other.org"]','static',0,0);
        INSERT INTO database_instances(name,driver,password,created_at,updated_at) VALUES
          ('visible-db','sqlite','sensitive-field',0,0),('hidden-db','sqlite','',0,0);
        INSERT INTO bots(user_id,name,created_at,updated_at) VALUES(1,'mine',0,0),(2,'hidden-bot',0,0);
        INSERT INTO connections(user_id,kind,name,account,status) VALUES (1,'muse','own-muse','private-field','manual'),(2,'muse','hidden-muse','','manual');
        "#)?;Ok(())
    }).await.unwrap();
    let result = request_json(addr, "GET", "/health-center/resources", AUTH, "", 200).await;
    let data = result["data"]["items"].to_string();
    for expected in ["visible-db", "allowed-site", "mine", "own-muse"] {
        assert!(data.contains(expected), "{data}");
    }
    for forbidden in ["hidden-", "private-field", "sensitive-field"] {
        assert!(!data.contains(forbidden), "{data}");
    }
    let result = request_json(
        addr,
        "GET",
        "/health-center/resources?q=ExAmPlE.ORG",
        AUTH,
        "",
        200,
    )
    .await;
    assert_eq!(result["data"]["items"][0]["name"], "allowed-site");
    assert_eq!(result["data"]["items"].as_array().unwrap().len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn digest_boundaries_and_notifications_are_per_user_and_idempotent() {
    let (state, addr, dir) = setup("admin").await;
    let today = midnight(1_800_000_000);
    assert_eq!((today + 8 * 3600) % DAY, 0);
    state.db.with_conn(move |c| {
        for (ts,cpu) in [(today-DAY-1,100),(today-DAY,44),(today-1,65),(today,99)] {
            c.execute("INSERT INTO metric_samples(ts,cpu_percent,mem_used_bytes,mem_total_bytes,load1,net_rx_bytes,net_tx_bytes,disk_used_bytes,disk_total_bytes) VALUES(?1,?2,20,100,0,0,0,0,0)",params![ts,cpu])?;
        }
        c.execute("INSERT INTO alert_events(ts,event,kind,value,threshold,created_at) VALUES(?1,'firing','cpu',91,90,?1),(?1,'resolved','cpu',82,90,?1)",[today-1])?;
        Ok(())
    }).await.unwrap();
    let access = hub::user_access(&state, 1).await.unwrap();
    let report = state
        .db
        .with_conn(move |c| digest(c, &access, today - DAY))
        .await
        .unwrap();
    let line = report.lines.iter().find(|l| l.kind == "metrics").unwrap();
    assert!(line.detail.contains("2 个样本") && line.detail.contains("65.0%") && !line.attention);
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.kind == "alerts" && l.detail.contains("触发 1 次") && l.attention)
    );
    request_json(
        addr,
        "GET",
        "/health-center/daily?days_ago=31",
        AUTH,
        "",
        400,
    )
    .await;
    request_json(
        addr,
        "PUT",
        "/events/daily-subscription",
        AUTH,
        r#"{"enabled":true}"#,
        200,
    )
    .await;
    let due = state
        .db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT next_day FROM daily_subscriptions WHERE user_id=1",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    deliver_due(&state, due - 1).await.unwrap();
    let unread = || request_json(addr, "GET", "/events/unread-count", AUTH, "", 200);
    assert_eq!(unread().await["data"]["unread_count"], 0);
    deliver_due(&state, due).await.unwrap();
    deliver_due(&state, due + 1).await.unwrap();
    assert_eq!(unread().await["data"]["unread_count"], 1);
    request_json(
        addr,
        "PUT",
        "/events/daily-subscription",
        AUTH,
        r#"{"enabled":false}"#,
        200,
    )
    .await;
    deliver_due(&state, due + DAY).await.unwrap();
    let events = request_json(addr, "GET", "/events", AUTH, "", 200).await;
    assert_eq!(events["data"]["items"][0]["kind"], "daily.report");
    assert_eq!(events["data"]["unread_count"], 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn viewer_cannot_subscribe_or_observe_a_private_account() {
    let (state, addr, dir) = setup("viewer").await;
    state.db.with_conn(|c|{ c.execute("INSERT INTO connections(user_id,kind,name,status) VALUES(1,'muse','private','manual')",[])?;Ok(()) }).await.unwrap();
    let list = request_json(addr, "GET", "/health-center/resources", AUTH, "", 200).await;
    assert!(!list.to_string().contains("private"));
    let report = request_json(addr, "GET", "/health-center/daily", AUTH, "", 200).await;
    assert!(report["data"]["subscribed"].is_null());
    assert!(
        !report["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "connection" || l["kind"] == "bot")
    );
    request_json(
        addr,
        "PUT",
        "/events/daily-subscription",
        AUTH,
        r#"{"enabled":true}"#,
        403,
    )
    .await;
    std::fs::remove_dir_all(dir).unwrap();
}
