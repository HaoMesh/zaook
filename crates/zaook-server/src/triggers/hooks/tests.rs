use super::*;
use crate::triggers::tests::test_db;

fn settings() -> Settings {
    Settings {
        name: "上线检查".into(),
        task: "仅执行固定巡检".into(),
        cooldown_secs: 60,
        enabled: true,
    }
}

#[test]
fn only_bounded_event_ids_are_accepted() {
    for body in [
        r#"{}"#,
        r#"{"event_id":"ok","task":"覆盖固定任务"}"#,
        r#"{"event_id":"ok","payload":{}}"#,
        r#"{"event_id":"ok","event_id":"other"}"#,
    ] {
        assert!(serde_json::from_str::<Delivery>(body).is_err());
    }
    for event_id in [String::new(), "a".repeat(129), "a\nb".into(), "a b".into()] {
        assert_eq!(
            Delivery { event_id }.fingerprint().unwrap_err().code(),
            "invalid_event_id"
        );
    }
    assert!(
        Delivery {
            event_id: "Az9.:-_0".repeat(16)
        }
        .fingerprint()
        .is_ok()
    );
}

#[tokio::test]
async fn claims_are_owner_scoped_and_disabled_hooks_or_bots_cannot_run() {
    test_db().await.with_conn(|conn| {
        let mut input = settings();
        let id = save(conn, 1, 1, None, &input)?;
        assert_eq!(save(conn, 2, 1, None, &input).unwrap_err().code(), "hook_not_found");
        assert_eq!(save(conn, 2, 2, Some(id), &input).unwrap_err().code(), "hook_not_found");
        assert_eq!(claim(conn, 2, id, "event", 10).unwrap_err().code(), "hook_not_found");
        input.enabled = false;
        save(conn, 1, 1, Some(id), &input)?;
        assert_eq!(claim(conn, 1, id, "event", 10).unwrap_err().code(), "hook_disabled");
        input.enabled = true;
        save(conn, 1, 1, Some(id), &input)?;
        conn.execute("UPDATE bots SET enabled=0 WHERE id=1", [])?;
        assert_eq!(claim(conn, 1, id, "event", 10).unwrap_err().code(), "hook_disabled");
        conn.execute("UPDATE bots SET enabled=1 WHERE id=1", [])?;
        assert!(matches!(claim(conn, 1, id, "event", 10)?, Claim::Start { bot_id: 1, task, .. } if task == input.task));
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn duplicate_and_concurrent_deliveries_do_not_dispatch_again() {
    let db = test_db().await;
    let id = db
        .with_conn(|conn| save(conn, 1, 1, None, &settings()))
        .await
        .unwrap();
    let deliver = || db.with_conn(move |conn| claim(conn, 1, id, "first", 100));
    let (a, b) = tokio::join!(deliver(), deliver());
    let event = match (a.unwrap(), b.unwrap()) {
        (Claim::Start { event, .. }, Claim::Duplicate(None))
        | (Claim::Duplicate(None), Claim::Start { event, .. }) => event,
        other => panic!("重复投递未互斥：{other:?}"),
    };
    db.with_conn(move |conn| {
        assert_eq!(
            claim(conn, 1, id, "second", 100).unwrap_err().code(),
            "hook_cooldown"
        );
        finish(conn, event, Some(81))?;
        assert_eq!(
            claim(conn, 1, id, "second", 159).unwrap_err().code(),
            "hook_cooldown"
        );
        let Claim::Start { event, .. } = claim(conn, 1, id, "second", 160)? else {
            panic!("冷却已结束")
        };
        finish(conn, event, Some(82))?;
        // A later delivery and a settings change cannot erase the old receipt.
        save(conn, 1, 1, Some(id), &settings())?;
        assert!(matches!(
            claim(conn, 1, id, "first", 9999)?,
            Claim::Duplicate(Some(81))
        ));
        let other = save(conn, 2, 2, None, &settings())?;
        assert!(matches!(
            claim(conn, 2, other, "first", 100)?,
            Claim::Start { bot_id: 2, .. }
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn waiting_approval_still_blocks_after_cooldown() {
    test_db().await.with_conn(|conn| {
        let id = save(conn, 1, 1, None, &settings())?;
        let Claim::Start { event, .. } = claim(conn, 1, id, "a", 100)? else { panic!("首次投递应被接收") };
        conn.execute("INSERT INTO bot_sessions (bot_id,user_id,title,created_at,updated_at) VALUES (1,1,'Webhook',100,100)", [])?;
        let session = conn.last_insert_rowid();
        conn.execute("INSERT INTO bot_runs (user_id,bot_id,session_id,status,runtime,created_at) VALUES (1,1,?1,'waiting_approval','local',100)", [session])?;
        let run = conn.last_insert_rowid();
        finish(conn, event, Some(run))?;
        assert_eq!(claim(conn, 1, id, "b", 1000).unwrap_err().code(), "hook_busy");
        conn.execute("DELETE FROM bot_sessions WHERE id=?1", [session])?;
        assert!(matches!(claim(conn, 1, id, "a", 1000)?, Claim::Duplicate(Some(previous)) if previous == run));
        assert!(matches!(claim(conn, 1, id, "b", 1000)?, Claim::Start { .. }));
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn rejected_start_can_be_retried_without_waiting() {
    test_db()
        .await
        .with_conn(|conn| {
            let id = save(conn, 1, 1, None, &settings())?;
            let Claim::Start { event, .. } = claim(conn, 1, id, "retry", 100)? else {
                panic!("首次投递应被接收")
            };
            finish(conn, event, None)?;
            assert!(matches!(
                claim(conn, 1, id, "retry", 100)?,
                Claim::Start { .. }
            ));
            Ok(())
        })
        .await
        .unwrap();
}
