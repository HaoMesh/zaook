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
        observation: Default::default(),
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
                observation: Default::default(),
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
            observation: Default::default(),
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
            observation: Default::default(),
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

#[test]
fn extreme_health_calculations_and_manual_secrets() {
    assert_eq!(
        compute_health("verified", Some(i64::MAX - 1), Some(i64::MAX), None),
        "warning"
    );
    assert_eq!(
        compute_health("verified", Some(i64::MAX / 2), Some(i64::MAX), Some(8)),
        "ok"
    );
    assert_eq!(compute_health("verified", None, None, Some(7)), "warning");
    assert_eq!(compute_health("verified", None, None, Some(0)), "warning");
    assert_eq!(compute_health("verified", None, None, Some(-1)), "critical");
    for kind in ["muse", "bot"] {
        for value in [
            "sk-private-value",
            "Bearer private",
            "12345:private-bot-key",
            "https://example.org",
        ] {
            let mut account = input(kind, "");
            account.account = value.into();
            assert!(account.validate(true).is_err());
        }
    }
    assert!(
        serde_json::from_value::<operations::Usage>(
            json!({"revision":1,"used":1,"limit":2,"unit":"次","period":"day","token":"secret"})
        )
        .is_err()
    );
}

fn usage(revision: i64, used: i64) -> operations::Usage {
    operations::Usage {
        revision,
        used,
        limit: 100,
        unit: "次".into(),
        period: "month".into(),
        reset_on: None,
    }
}

#[tokio::test]
async fn offline_import_has_owned_provenance_and_does_not_validate_or_leak() {
    let f = Fixture::new().await;
    let id = save(&f.db, f.owner, None, input("muse", "")).await.unwrap();
    assert!(
        operations::apply_usage(&f.db, f.other, id, usage(1, 50))
            .await
            .is_err()
    );
    let mut invalid = usage(1, 50);
    invalid.reset_on = Some("2030-02-29".into());
    assert!(
        operations::apply_usage(&f.db, f.owner, id, invalid)
            .await
            .is_err()
    );
    assert!(
        operations::apply_usage(&f.db, f.owner, id, usage(1, -1))
            .await
            .is_err()
    );
    operations::apply_usage(&f.db, f.owner, id, usage(1, 93))
        .await
        .unwrap();
    assert_eq!(
        operations::apply_usage(&f.db, f.owner, id, usage(1, 3))
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    let rows = items(&f.db, f.owner).await.unwrap();
    assert_eq!(rows[0]["quota_used"], 93);
    assert_eq!(rows[0]["quota_source"], "manual");
    assert_eq!(rows[0]["status"], "manual");
    assert!(rows[0]["imported_at"].is_i64());
    assert!(
        monitoring::history(&f.db, f.other, id)
            .await
            .unwrap()
            .is_empty()
    );
    let history = monitoring::history(&f.db, f.owner, id).await.unwrap();
    assert_eq!(history[0]["health"], "warning");
    assert!(!history[0].to_string().contains("private"));
    let mut edited = input("muse", "");
    edited.quota_used = Some(12);
    save(&f.db, f.owner, Some(id), edited).await.unwrap();
    assert!(items(&f.db, f.owner).await.unwrap()[0]["imported_at"].is_null());
}

#[tokio::test]
async fn alarms_are_owner_scoped_retry_safe_and_rearmed_only_after_recovery() {
    let f = Fixture::new().await;
    let db = &f.db;
    let owner = f.owner;
    let mut profile = input("bot", "");
    profile.expires_on = Some("2000-01-01".into());
    let id = save(db, owner, None, profile).await.unwrap();
    monitoring::deliver(db, f.other, id).await.unwrap();
    monitoring::deliver(db, owner, id).await.unwrap();
    for (revision, used) in [
        (1, 89),
        (2, 90),
        (3, 92),
        (4, 100),
        (5, 105),
        (6, 40),
        (7, 90),
    ] {
        operations::apply_usage(db, owner, id, usage(revision, used))
            .await
            .unwrap();
        monitoring::deliver(db, owner, id).await.unwrap();
    }
    db.with_conn(move |c| {
        // Simulate a restart after push and before the acknowledgement.
        c.execute(
            "UPDATE connection_reminders SET delivered=0 WHERE connection_id=?1",
            [id],
        )?;
        monitoring::observe(c, owner, id, None)?;
        Ok(())
    })
    .await
    .unwrap();
    monitoring::deliver(db, owner, id).await.unwrap();
    let mut disabled = input("bot", "");
    disabled.enabled = false;
    disabled.expires_on = Some("2001-01-01".into());
    save(db, owner, Some(id), disabled).await.unwrap();
    monitoring::deliver(db, owner, id).await.unwrap();
    db.with_conn(move |c| {
        let mut stmt=c.prepare("SELECT user_id,kind,level,title,detail FROM hub_events WHERE connection_id=?1 ORDER BY id")?;
        let rows=stmt.query_map([id],|r|{
            assert_eq!(r.get::<_,i64>(0)?,owner);
            for col in [3,4]{assert!(!r.get::<_,String>(col)?.contains("private"));}
            Ok((r.get::<_,String>(1)?,r.get::<_,String>(2)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows,vec![("connection.expiry".into(),"error".into()),("connection.quota".into(),"warning".into()),("connection.quota".into(),"error".into()),("connection.quota".into(),"warning".into())]);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn muse_sync_is_owner_scoped_monotonic_and_separate_from_manual_quota() {
    let f = Fixture::new().await;
    let owner = f.owner;
    let mut profile = input("muse", "");
    profile.quota_used = Some(7);
    let id = save(&f.db, owner, None, profile).await.unwrap();
    let now = crate::auth::now_unix() * 1000;
    let document = json!({"schemaVersion":1,"allowance":{"asOfMs":now,"window":{"usedPercent":12.5,"resetsAtMs":now+3600000},"weekly":{"usedPercent":95,"resetsAtMs":now+86400000},"unknown":"omit-me"}});
    let (state, _addr) =
        crate::hub_common::spawn_test_app(f.db.clone(), "qa.toml", f.dir.join("panel.db")).await;
    std::fs::write(
        f.dir.join(format!("{}-{id}.json", f.other)),
        document.to_string(),
    )
    .unwrap();
    muse::sync(&state, f.dir.clone()).await.unwrap();
    assert!(items(&f.db, owner).await.unwrap()[0]["muse_allowance"].is_null());
    let file = f.dir.join(format!("{owner}-{id}.json"));
    std::os::unix::fs::symlink(f.dir.join(format!("{}-{id}.json", f.other)), &file).unwrap();
    muse::sync(&state, f.dir.clone()).await.unwrap();
    assert!(items(&f.db, owner).await.unwrap()[0]["muse_allowance"].is_null());
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, document.to_string()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    muse::sync(&state, f.dir.clone()).await.unwrap();
    let mut stale = document.clone();
    stale["allowance"]["asOfMs"] = json!(now - 1000);
    stale["allowance"]["weekly"]["usedPercent"] = json!(5);
    std::fs::write(file, stale.to_string()).unwrap();
    muse::sync(&state, f.dir.clone()).await.unwrap();
    let rows = summaries(&f.db, owner, &[id]).await.unwrap();
    assert_eq!(rows[0]["muse_allowance"]["weekly"]["usedPercent"], 95.0);
    assert_eq!(rows[0]["muse_allowance"]["window"]["usedPercent"], 12.5);
    assert_eq!(rows[0]["quota_used"], 7);
    assert_eq!(rows[0]["status"], "manual");
    assert_eq!(rows[0]["health"], "warning");
    assert!(!rows[0].to_string().contains("omit-me"));
    assert!(summaries(&f.db, f.other, &[id]).await.is_err());
    let events=f.db.with_conn(move |c|Ok(c.query_row("SELECT count(*) FROM hub_events WHERE user_id=?1 AND kind='connection.muse_weekly'",[owner],|r| r.get::<_,i64>(0))?)).await.unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn dedicated_rotation_keeps_account_history_but_discards_provider_observations() {
    let f = Fixture::new().await;
    let owner = f.owner;
    let db = &f.db;
    let id = save(db, owner, None, input("cloudflare", "old-token"))
        .await
        .unwrap();
    let manual = save(db, owner, None, input("bot", "")).await.unwrap();
    let rotation = || operations::Rotation {
        revision: 1,
        token: "new-token".into(),
    };
    assert!(
        operations::rotate_token(db, f.other, id, rotation())
            .await
            .is_err()
    );
    assert!(
        operations::rotate_token(db, owner, manual, rotation())
            .await
            .is_err()
    );
    record_check(
        db,
        owner,
        id,
        1,
        cloudflare::Check {
            status: "verified",
            total: Some(100),
            active: Some(90),
            observation: cloudflare::Observation {
                expires_on: Some("2099-12-31T23:59:59Z".into()),
                rate: Some(cloudflare::Rate {
                    remaining: 5,
                    limit: 100,
                    window: 300,
                    resets_at: crate::hub_common::now_unix() + 300,
                }),
            },
        },
    )
    .await
    .unwrap();
    let rows = items(db, owner).await.unwrap();
    let cf = rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(cf["health"], "warning");
    assert!(cf["quota_limit"].is_null() && cf["quota_used"].is_null());
    assert_eq!(cf["api_rate"]["remaining"], 5);
    assert!(cf["token_expires_at"].is_i64());
    operations::rotate_token(db, owner, id, rotation())
        .await
        .unwrap();
    assert_eq!(
        operations::rotate_token(db, owner, id, rotation())
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        credentials(db, owner, id, "cloudflare").await.unwrap().1,
        "new-token"
    );
    let rows = items(db, owner).await.unwrap();
    let cf = rows.iter().find(|row| row["id"] == id).unwrap();
    assert!(cf["api_rate"].is_null() && cf["token_expires_at"].is_null());
    assert!(cf["latest_check"].is_null() && cf["checked_at"].is_null());
    let history = monitoring::history(db, owner, id).await.unwrap();
    assert_eq!(history[0]["status"], "unverified");
    assert_eq!(history[1]["status"], "verified");
    assert!(!Value::Array(history).to_string().contains("-token"));
}
