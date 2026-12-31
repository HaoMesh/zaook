use super::*;
use crate::{
    config::Config,
    diskscan::tests::{TempDir, wait_done},
    files,
    metrics::MetricsHub,
};
use std::{fs, os::unix::fs::symlink};

#[test]
fn rejects_ambiguous_paths_and_non_local_targets() {
    let temp = TempDir::new("vault_paths");
    let root = Vault::register(&temp.path.join("panel")).unwrap();
    for p in [
        "/",
        "relative",
        "/tmp/../etc",
        "/root",
        "/etc",
        "/sys/data",
        "/tmp/a/…",
        "/tmp/.zaook-ssl/key.pem",
        "/tmp//file",
        "/tmp/./file",
    ] {
        assert!(root.check_original(p).is_err(), "{p}");
    }
    assert!(check_batch(&["/tmp/a/b", "/tmp/a"]).is_err());
    assert!(check_batch(&["/tmp/a", "/tmp/a"]).is_err());
    assert!(check_batch(&["/tmp/a", "/tmp/ab"]).is_ok());
    assert!(
        serde_json::from_value::<Target>(json!({"id":"abc", "confirm":true, "path":"/etc"}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<Policy>(json!({"days":2,"confirm":true,"paths":["/tmp"]}))
            .is_err()
    );
    let actual = temp.path.join("actual");
    fs::create_dir(&actual).unwrap();
    fs::write(actual.join("item"), b"private").unwrap();
    let alias = temp.path.join("alias");
    symlink(&actual, &alias).unwrap();
    assert!(Original::open(alias.join("item").to_str().unwrap()).is_err());
    assert!(
        Original::open(alias.to_str().unwrap())
            .unwrap()
            .stamp()
            .is_err()
    );
    fs::create_dir(temp.path.join("panel")).unwrap();
    symlink(&actual, temp.path.join("panel/.zaook-quarantine")).unwrap();
    assert!(root.open(true).is_err());
    assert_eq!(fs::read(actual.join("item")).unwrap(), b"private");
}

async fn fixture(temp: &TempDir) -> Access {
    let db = Db::open(Path::new(":memory:")).unwrap();
    let owner = db
        .create_user("owner".into(), "!".into(), now_unix())
        .await
        .unwrap();
    let mut config = Config::default();
    config.storage.db_path = temp.path.join("panel/state.db");
    fs::create_dir(temp.path.join("panel")).unwrap();
    let state = AppState::new(
        config,
        temp.path.join("panel/config.toml"),
        db,
        MetricsHub::new(),
    )
    .await
    .unwrap();
    state
        .modules
        .change(&state, "files", crate::modules::Change::Enable)
        .await
        .unwrap();
    user_access(&state, owner).await.unwrap()
}

async fn prepare(access: &Access, folder: &Path, paths: &[&str]) -> Store {
    let manager = &access.state.diskscan;
    let scan_id = manager.start(folder.to_str().unwrap()).unwrap().scan_id;
    assert_eq!(wait_done(manager, &scan_id).state, "done");
    let request = PlanRequest {
        scan_id,
        paths: paths
            .iter()
            .map(|name| folder.join(name).to_str().unwrap().into())
            .collect(),
    };
    let plan = plan(access.clone(), Ok(Json(request)))
        .await
        .unwrap()
        .0
        .data;
    Store {
        scan_id: plan.scan_id,
        items: plan.items,
        confirm: true,
        days: plan.days,
    }
}

#[tokio::test]
async fn review_detects_races_and_owner_restore_never_replaces() {
    let temp = TempDir::new("vault_restore");
    let access = fixture(&temp).await;
    let input = temp.path.join("input");
    fs::create_dir(&input).unwrap();
    let original = input.join("item");
    fs::write(&original, b"initial").unwrap();
    let body = prepare(&access, &input, &["item"]).await;
    fs::write(&original, b"new content").unwrap();
    assert!(put_batch(access.clone(), body).await.is_err());
    let body = prepare(&access, &input, &["item"]).await;
    put_batch(access.clone(), body).await.unwrap();
    assert!(!original.exists());
    let mut items = list(access.clone()).await.unwrap().0.data.items;
    let item = items.pop().unwrap();
    assert_eq!(item.status, "stored");
    assert!(item.expires_at.is_none());
    assert!(item.before_bytes.is_some() && item.after_bytes.is_some());
    let other = access
        .state
        .db
        .create_user("other".into(), "!".into(), now_unix())
        .await
        .unwrap();
    let guest = user_access(&access.state, other).await.unwrap();
    assert!(list(guest.clone()).await.unwrap().0.data.items.is_empty());
    assert_eq!(
        change(guest, item.id.clone(), Op::Purge)
            .await
            .unwrap_err()
            .status(),
        StatusCode::NOT_FOUND
    );
    let bin = temp.path.join("panel/.zaook-quarantine");
    let alias = temp.path.join("alias");
    symlink(&bin, &alias).unwrap();
    for dir in [&bin, &alias] {
        assert!(files::read(dir.join(&item.id).to_str().unwrap()).is_err());
    }
    let unrelated = input.join(".zaook-quarantine");
    fs::create_dir(&unrelated).unwrap();
    assert!(files::stat(unrelated.to_str().unwrap()).is_ok());
    fs::write(&original, b"keep").unwrap();
    assert_eq!(
        change(access.clone(), item.id.clone(), Op::Restore)
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(fs::read(&original).unwrap(), b"keep");
    fs::remove_file(&original).unwrap();
    symlink(input.join("does-not-exist"), &original).unwrap();
    assert_eq!(
        change(access.clone(), item.id.clone(), Op::Restore)
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    fs::remove_file(&original).unwrap();
    change(access, item.id, Op::Restore).await.unwrap();
    assert_eq!(fs::read(&original).unwrap(), b"new content");
}

#[tokio::test]
async fn sweep_requires_opt_in_current_permissions_and_expiry() {
    let temp = TempDir::new("vault_expire");
    let access = fixture(&temp).await;
    let input = temp.path.join("input");
    fs::create_dir_all(input.join("old")).unwrap();
    let untouched = input.join("keep");
    fs::write(&untouched, b"outside").unwrap();
    symlink(&untouched, input.join("old/link")).unwrap();
    fs::write(input.join("old/file"), b"inside").unwrap();
    fs::write(input.join("fresh"), b"later").unwrap();
    let unset = prepare(&access, &input, &["old"]).await;
    assert!(
        retention(
            access.clone(),
            Ok(Json(Policy {
                days: 1,
                confirm: false
            }))
        )
        .await
        .is_err()
    );
    let _ = retention(
        access.clone(),
        Ok(Json(Policy {
            days: 1,
            confirm: true,
        })),
    )
    .await
    .unwrap();
    assert!(put_batch(access.clone(), unset).await.is_err());
    let body = prepare(&access, &input, &["old", "fresh"]).await;
    put_batch(access.clone(), body).await.unwrap();
    let state = &access.state;
    let db = &state.db;
    let old = input.join("old");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("new"), b"replacement").unwrap();
    db.with_conn(move |c| {
        c.execute(
            "UPDATE disk_quarantine SET created_at=?1,expires_at=?2 WHERE original=?3",
            params![now_unix() - 2 * DAY, now_unix() - 1, old.to_str().unwrap()],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    db.update_user_role(access.user_id, "viewer".into())
        .await
        .unwrap();
    sweep(state).await.unwrap();
    assert!(
        list(access.clone())
            .await
            .unwrap()
            .0
            .data
            .items
            .iter()
            .all(|i| i.status == "stored")
    );
    db.update_user_role(access.user_id, "admin".into())
        .await
        .unwrap();
    sweep(state).await.unwrap();
    let listed = list(access.clone()).await.unwrap().0.data.items;
    let old = listed
        .iter()
        .find(|i| i.original.ends_with("/old"))
        .unwrap();
    assert_eq!(old.status, "expired");
    assert!(old.before_bytes.is_some() && old.after_bytes.is_some());
    assert_eq!(fs::read(&untouched).unwrap(), b"outside");
    assert_eq!(fs::read(input.join("old/new")).unwrap(), b"replacement");
    assert!(
        listed
            .iter()
            .any(|i| i.original.ends_with("/fresh") && i.status == "stored")
    );
    let _ = retention(
        access.clone(),
        Ok(Json(Policy {
            days: 0,
            confirm: true,
        })),
    )
    .await
    .unwrap();
    assert!(
        list(access)
            .await
            .unwrap()
            .0
            .data
            .items
            .iter()
            .any(|i| i.status == "stored" && i.expires_at.is_none())
    );
}
