use super::*;
use std::path::PathBuf;

struct Fixture {
    db: Db,
    dir: PathBuf,
    owner: i64,
    other: i64,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("zaook-connections-{}", rand::random::<u64>()));
        let db = Db::open(&dir.join("panel.db")).unwrap();
        let owner = db.create_user("owner".into(), "x".into(), 1).await.unwrap();
        let other = db.create_user("other".into(), "x".into(), 1).await.unwrap();
        Self {
            db,
            dir,
            owner,
            other,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn input(kind: &str, token: &str) -> Input {
    serde_json::from_value(json!({
        "kind":kind, "name":"private-label", "account":"private@example.org", "token":token,
        "model":if kind == "llm" { "test-model" } else { "" }
    }))
    .unwrap()
}

#[tokio::test]
async fn owner_only_credentials_revision_and_bound_delete() {
    let f = Fixture::new().await;
    let db = &f.db;
    let owner = f.owner;
    let id = save(db, owner, None, input("llm", "original-key"))
        .await
        .unwrap();
    assert!(llm_credentials(db, f.other, id).await.is_err());
    assert!(summaries(db, owner, &[id]).await.is_err());
    assert!(items(db, f.other).await.unwrap().is_empty());
    assert!(
        save(db, f.other, Some(id), input("llm", "rogue-key"))
            .await
            .is_err()
    );
    assert!(delete(db, f.other, id).await.is_err());
    assert!(
        save(db, owner, Some(id), input("cloudflare", ""))
            .await
            .is_err()
    );
    save(db, owner, Some(id), input("llm", "")).await.unwrap();
    assert_eq!(
        llm_credentials(db, owner, id).await.unwrap(),
        ("test-model".into(), "original-key".into(), 2)
    );
    save(db, owner, Some(id), input("llm", "rotated-key"))
        .await
        .unwrap();
    let (_, token, rev) = llm_credentials(db, owner, id).await.unwrap();
    assert_eq!(token, "rotated-key");
    assert_eq!(rev, 3);
    db.with_conn(move |c| {
        let enc: String =
            c.query_row("SELECT token_enc FROM connections WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        assert!(enc.starts_with("v1:") && !enc.contains("rotated-key"));
        c.execute(
            "INSERT INTO bots(user_id,name,runtime,connection_id,created_at,updated_at)
                    VALUES (?1,'summary','llm',?2,1,1)",
            [owner, id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let list = Value::Array(items(db, owner).await.unwrap()).to_string();
    assert!(!list.contains("rotated-key") && !list.contains("v1:"));
    assert_eq!(
        delete(db, owner, id).await.unwrap_err().status(),
        StatusCode::CONFLICT
    );
    let mut disabled = input("llm", "");
    disabled.enabled = false;
    save(db, owner, Some(id), disabled).await.unwrap();
    assert!(llm_credentials(db, owner, id).await.is_err());
}

#[tokio::test]
async fn old_checks_cannot_validate_rotated_tokens_or_reveal_contacts() {
    let f = Fixture::new().await;
    let db = &f.db;
    let id = save(db, f.owner, None, input("cloudflare", "cf-secret"))
        .await
        .unwrap();
    let other = save(db, f.other, None, input("bot", "")).await.unwrap();
    let check = || cloudflare::Check {
        status: "verified",
        total: Some(12),
        active: Some(9),
    };
    assert!(credentials(db, f.other, id, "cloudflare").await.is_err());
    assert!(record_check(db, f.other, id, 1, check()).await.is_err());
    record_check(db, f.owner, id, 1, check()).await.unwrap();
    assert!(summaries(db, f.owner, &[id, other]).await.is_err());
    let rows = summaries(db, f.owner, &[id]).await.unwrap();
    assert_eq!(rows[0]["active_zones"], 9);
    assert!(!rows[0].to_string().contains("private"));
    assert!(!rows[0].to_string().contains("cf-secret"));
    save(db, f.owner, Some(id), input("cloudflare", "next-secret"))
        .await
        .unwrap();
    assert!(record_check(db, f.owner, id, 1, check()).await.is_err());
    let rows = summaries(db, f.owner, &[id]).await.unwrap();
    assert_eq!(rows[0]["status"], "unverified");
    assert!(rows[0]["checked_at"].is_null() && rows[0]["zone_count"].is_null());
    assert!(checks(db, f.owner, id).await.unwrap().is_empty());
    let history_view = items(db, f.owner).await.unwrap();
    assert!(history_view[0]["latest_check"].is_null());
}

#[tokio::test]
async fn manual_accounts_validate_quota_dates_and_keep_health_separate_from_verification() {
    let f = Fixture::new().await;
    let db = &f.db;
    let mut manual = input("muse", "");
    manual.expires_on = Some("2027-02-29".into());
    assert!(save(db, f.owner, None, manual).await.is_err());
    let mut first = input("muse", "");
    first.quota_used = Some(9);
    first.quota_limit = Some(10);
    let id = save(db, f.owner, None, first).await.unwrap();
    let mut second = input("muse", "");
    second.expires_on = Some("2000-02-29".into());
    let second_id = save(db, f.owner, None, second).await.unwrap();
    let rows = summaries(db, f.owner, &[second_id, id]).await.unwrap();
    assert_eq!(rows[0]["health"], "critical");
    assert_eq!(rows[1]["health"], "warning");
    assert_eq!(rows[1]["status"], "manual");
    let mut disabled = input("muse", "");
    disabled.enabled = false;
    save(db, f.owner, Some(id), disabled).await.unwrap();
    assert!(summaries(db, f.owner, &[second_id, id]).await.is_err());
    delete(db, f.owner, second_id).await.unwrap();
    assert!(summaries(db, f.owner, &[second_id]).await.is_err());
}

#[tokio::test]
async fn quota_period_reset_scope_validate_and_roundtrip() {
    let f = Fixture::new().await;
    let db = &f.db;
    let owner = f.owner;

    let mut bad = input("muse", "");
    bad.quota_period = "year".into();
    assert!(bad.validate(true).is_err());

    let mut reserved = input("muse", "");
    reserved.quota_source = "api".into();
    assert!(reserved.validate(true).is_err());

    let mut long_scope = input("muse", "");
    long_scope.resource_scope = "x".repeat(257);
    assert!(long_scope.validate(true).is_err());

    let mut control_scope = input("muse", "");
    control_scope.resource_scope = "a\nb".into();
    assert!(control_scope.validate(true).is_err());

    let mut bad_date = input("muse", "");
    bad_date.quota_reset_on = Some("2027-02-30".into());
    assert!(save(db, owner, None, bad_date).await.is_err());

    let mut good = input("muse", "");
    good.quota_period = "month".into();
    good.quota_reset_on = Some("2027-01-01".into());
    good.resource_scope = "  sites/prod  ".into();
    let id = save(db, owner, None, good).await.unwrap();

    let rows = items(db, owner).await.unwrap();
    let row = &rows[0];
    assert_eq!(row["quota_period"], "month");
    assert_eq!(row["quota_reset_on"], "2027-01-01");
    assert_eq!(row["quota_source"], "manual");
    assert_eq!(row["resource_scope"], "sites/prod");
    assert!(row["latest_check"].is_null());

    let sums = summaries(db, owner, &[id]).await.unwrap();
    assert_eq!(sums[0]["quota_period"], "month");
    assert_eq!(sums[0]["quota_reset_on"], "2027-01-01");
    assert_eq!(sums[0]["revision"], 1);
    assert!(sums[0].get("resource_scope").is_none());
    assert!(sums[0].get("name").is_none());
    assert!(sums[0].get("account").is_none());

    // Empty reset date normalizes to None on full-replace update.
    let mut cleared = input("muse", "");
    cleared.quota_reset_on = Some("   ".into());
    save(db, owner, Some(id), cleared).await.unwrap();
    let rows = items(db, owner).await.unwrap();
    assert!(rows[0]["quota_reset_on"].is_null());
    assert_eq!(rows[0]["quota_period"], "none");
}

#[tokio::test]
async fn check_history_is_owned_pruned_and_exposed_as_latest() {
    let f = Fixture::new().await;
    let db = &f.db;
    let owner = f.owner;
    let id = save(db, owner, None, input("cloudflare", "cf-secret"))
        .await
        .unwrap();
    let other = save(db, f.other, None, input("bot", "")).await.unwrap();
    assert!(checks(db, owner, other).await.is_err());
    assert!(checks(db, f.other, id).await.is_err());

    for _ in 0..55 {
        record_check(
            db,
            owner,
            id,
            1,
            cloudflare::Check {
                status: "verified",
                total: Some(4),
                active: Some(3),
            },
        )
        .await
        .unwrap();
    }
    record_check(
        db,
        owner,
        id,
        1,
        cloudflare::Check {
            status: "limited",
            total: Some(4),
            active: Some(2),
        },
    )
    .await
    .unwrap();

    let count: i64 = db
        .with_conn(move |c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM connection_checks WHERE connection_id=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 50);

    let history = checks(db, owner, id).await.unwrap();
    assert_eq!(history.len(), 20);
    assert_eq!(history[0]["status"], "limited");
    assert_eq!(history[0]["health"], "warning");
    assert!(
        history[0]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("受限"))
    );

    let listed = items(db, owner).await.unwrap();
    let row = &listed[0];
    assert_eq!(row["latest_check"]["status"], "limited");
    assert_eq!(row["latest_check"]["health"], "warning");
    assert!(row["latest_check"]["checked_at"].as_i64().is_some());

    record_check(
        db,
        owner,
        id,
        1,
        cloudflare::Check {
            status: "invalid",
            total: None,
            active: None,
        },
    )
    .await
    .unwrap();
    let history = checks(db, owner, id).await.unwrap();
    assert_eq!(history[0]["status"], "error");
    assert_eq!(history[0]["health"], "critical");
    assert!(
        history[0]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("失效"))
    );

    // Failure rows record error/critical with the given detail.
    db.with_conn(move |c| {
        insert_and_prune_check(
            c,
            owner,
            id,
            "error",
            "critical",
            "验证失败，请稍后重试",
            123,
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let history = checks(db, owner, id).await.unwrap();
    assert_eq!(history[0]["status"], "error");
    assert_eq!(history[0]["health"], "critical");
    assert_eq!(history[0]["checked_at"], 123);
    assert_eq!(history[0]["detail"], "验证失败，请稍后重试");
}

#[test]
fn reject_unsupported_secrets_endpoints_and_invalid_quotas() {
    assert!(input("muse", "secret").validate(true).is_err());
    assert!(input("bot", "secret").validate(true).is_err());
    assert!(input("llm", "").validate(true).is_err());
    assert!(input("cloudflare", "a\r\nX: b").validate(true).is_err());
    assert!(
        serde_json::from_value::<Input>(
            json!({"kind":"llm","name":"A","url":"https://example.org"})
        )
        .is_err()
    );
    let mut manual = input("bot", "");
    manual.quota_limit = Some(0);
    assert!(manual.validate(true).is_err());
    manual.quota_limit = Some(2);
    manual.quota_used = Some(-1);
    assert!(manual.validate(true).is_err());
}
