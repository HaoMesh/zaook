use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("zaook-cert-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

use material::{parse_cert_text, parse_openssl_time};
use std::os::unix::fs::{PermissionsExt, symlink};

fn paths(dir: &Path) -> CertPaths {
    CertPaths {
        dirs: vec![dir.join("live"), dir.join("ssl")],
        issue_dir: dir.join("issued"),
        openssl_bin: "openssl".into(),
    }
}

fn nginx(dir: &Path, fail: &str) -> WebsitePaths {
    let script = dir.join(format!("nginx{fail}"));
    fs::write(
        &script,
        format!("#!/bin/sh\nif [ \"$1\" = \"{fail}\" ]; then exit 1; fi\nexit 0\n"),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    WebsitePaths {
        nginx_bin: script,
        conf_dir: dir.join("conf.d"),
        pid_file: dir.join("nginx.pid"),
        app_unit_dir: dir.join("units"),
        systemctl_bin: "/bin/true".into(),
        journalctl_bin: "/bin/true".into(),
        htpasswd_dir: dir.join("htpasswd"),
        openssl_bin: "openssl".into(),
    }
}

fn request(name: &str) -> IssueInput {
    IssueInput {
        name: name.into(),
        primary_domain: "demo.example.com".into(),
        san_domains: vec!["*.other.test".into(), "www.demo.example.com".into()],
        days: 15,
        key_type: "EC256".into(),
        ..Default::default()
    }
}

#[test]
fn parses_openssl_time_and_cert_text() {
    let ts = parse_openssl_time("notAfter=Apr  1 00:00:00 2026 GMT").unwrap();
    // 2026-04-01 00:00:00 UTC
    assert_eq!(ts, 1775001600);
    assert!(parse_openssl_time("garbage").is_none());

    let text = "subject=CN = demo.example.com, O = Demo\nissuer=CN = R3\nnotBefore=Jan  1 00:00:00 2026 GMT\nnotAfter=Apr  1 00:00:00 2026 GMT\nX509v3 Subject Alternative Name:\n    DNS:demo.example.com, DNS:www.demo.example.com\n";
    let now = ts - 10 * 86400;
    let info = parse_cert_text("demo", "/etc/ssl/demo.crt", text, now, false).unwrap();
    assert_eq!(info.subject, "demo.example.com");
    assert_eq!(info.issuer, "R3");
    assert_eq!(
        info.domains().collect::<Vec<_>>(),
        vec!["demo.example.com", "www.demo.example.com"]
    );
    assert_eq!(info.days_left, 10);
    assert_eq!(info.status, "expiring");

    let expired = parse_cert_text("demo", "/x", text, ts + 86400, false).unwrap();
    assert_eq!(expired.status, "expired");
}

#[test]
fn validates_issue_input() {
    let ok = IssueInput {
        name: "Demo-Site".into(),
        domains: vec!["demo.example.com".into(), "www.demo.example.com".into()],
        days: 0,
        ..Default::default()
    };
    assert_eq!(
        validate_issue(&ok).unwrap(),
        (
            "demo-site".to_string(),
            vec![
                "demo.example.com".to_string(),
                "www.demo.example.com".to_string()
            ],
            365
        )
    );
    let bad_name = IssueInput {
        name: "x".into(),
        domains: vec!["a.example.com".into()],
        days: 30,
        ..Default::default()
    };
    assert!(validate_issue(&bad_name).is_err());
    let bad_domain = IssueInput {
        name: "demo".into(),
        domains: vec!["bad domain".into()],
        days: 30,
        ..Default::default()
    };
    assert!(validate_issue(&bad_domain).is_err());
    let bad_days = IssueInput {
        name: "demo".into(),
        domains: vec!["a.example.com".into()],
        days: 5000,
        ..Default::default()
    };
    assert!(validate_issue(&bad_days).is_err());
}

#[test]
fn expiry_threshold_and_short_lived_renewal() {
    assert_eq!(validity(30 * DAY + 1, 0).1, "ok");
    assert_eq!(validity(30 * DAY, 0).1, "expiring");
    assert_eq!(validity(1, 0).1, "expiring");
    assert_eq!(validity(0, 0).1, "expired");
    let mut c = CertInfo {
        valid_from: 0,
        valid_to: DAY,
        ..Default::default()
    };
    assert!(!c.due(DAY));
    c.auto_renew = true;
    assert!(!c.due(0));
    assert!(c.due(DAY - 1));
}

#[tokio::test]
async fn ca_upload_and_discovery_keep_secrets_and_ownership_separate() {
    let dir = temp_dir("inventory");
    let db = Db::open(&dir.join("panel.db")).unwrap();
    let p = paths(&dir);
    let web = nginx(&dir, "");
    let first = sign(&db, p.clone(), web.clone(), request("demo"), None)
        .await
        .unwrap();
    assert_eq!(first.issuer, "Zaook Local Root CA");
    assert_eq!(first.key_type, "EC256");
    assert_eq!(first.primary_domain, "demo.example.com");
    assert_eq!(first.san_domains, ["*.other.test", "www.demo.example.com"]);
    assert_eq!(first.status, "expiring");
    let root = p.issue_dir.join(PRIVATE_DIR).join("ca/ca.key");
    for file in [Path::new(&first.key_path), root.as_path()] {
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(crate::files::read(file.to_str().unwrap()).is_err());
        assert!(crate::files::download(file.to_str().unwrap()).is_err());
    }
    let mut input = request("other");
    input.key_type = "RSA2048".into();
    let second = sign(&db, p.clone(), web.clone(), input, None)
        .await
        .unwrap();
    assert_eq!(second.key_type, "RSA2048");
    let cert = fs::read_to_string(&first.path).unwrap();
    let key = fs::read_to_string(&first.key_path).unwrap();
    let upload = |pem: &str, k: &str| {
        material::upload(
            &p,
            UploadInput {
                name: "manual".into(),
                cert_pem: pem.into(),
                key_pem: k.into(),
            },
        )
    };
    assert!(upload("garbage", &key).is_err());
    assert!(upload(&cert, "garbage").is_err());
    assert!(upload(&format!("{cert}{key}"), &key).is_err());
    let bad_key = fs::read_to_string(&second.key_path).unwrap();
    assert_eq!(
        upload(&cert, &bad_key).err().unwrap().code(),
        "certificate_key_mismatch"
    );
    let manual = install(&db, web.clone(), upload(&cert, &key).unwrap(), None)
        .await
        .unwrap();
    assert_eq!(manual.source, "upload");
    assert!(!manual.managed);
    assert!(set_auto(&db, manual.id, true).await.is_err());
    assert!(delete_managed(&db, p.clone(), manual.id).await.is_err());

    let lineage = p.dirs[0].join("demo.example.com");
    fs::create_dir_all(&lineage).unwrap();
    symlink(&first.path, lineage.join("fullchain.pem")).unwrap();
    symlink(&first.key_path, lineage.join("privkey.pem")).unwrap();
    fs::create_dir_all(&p.dirs[1]).unwrap();
    fs::write(p.dirs[1].join("nginx.pem"), &cert).unwrap();
    fs::write(p.issue_dir.join("legacy.crt"), &cert).unwrap();
    let list = discover(&db, p.clone()).await.unwrap();
    assert_eq!(list.items.len(), 6);
    let acme = list.items.iter().find(|c| c.source == "acme").unwrap();
    assert_eq!(acme.name, "demo.example.com");
    let external = list.items.iter().find(|c| c.name == "legacy").unwrap();
    assert!(!external.managed);
    assert!(delete_managed(&db, p.clone(), external.id).await.is_err());
    set_auto(&db, acme.id, true).await.unwrap();
    let list = discover(&db, p.clone()).await.unwrap();
    assert_eq!(list.items.len(), 6);
    assert!(list.items.iter().any(|c| c.id == acme.id && c.auto_renew));
    let public = serde_json::to_string(&list).unwrap();
    assert!(
        !public.contains("PRIVATE KEY")
            && !public.contains("key_path")
            && !public.contains("key_pem")
    );
    db.with_conn(move |conn| {
        let stored: String = conn.query_row(
            "SELECT cert_pem FROM ssl_certificates WHERE id=?1",
            [manual.id],
            |r| r.get(0),
        )?;
        assert_eq!(stored, cert);
        Ok(())
    })
    .await
    .unwrap();
    delete_managed(&db, p.clone(), second.id).await.unwrap();
    assert!(!Path::new(&second.key_path).exists() && !Path::new(&second.path).exists());
    assert!(store::load(&db, second.id).await.is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn bind_rebind_and_renew_roll_back_files_and_rows() {
    let dir = temp_dir("bind");
    let db = Db::open(&dir.join("panel.db")).unwrap();
    let p = paths(&dir);
    let web = nginx(&dir, "");
    let site = website::validate_input(&website::WebsiteInput {
        id: 0,
        seed_index: false,
        settings: None,
        name: "example".into(),
        domains: vec!["demo.example.com".into(), "a.other.test".into()],
        kind: "static".into(),
        root_dir: "/var/www/site".into(),
        upstream: String::new(),
        listen_port: 80,
        enabled: true,
        ssl_cert: String::new(),
        ssl_key: String::new(),
    })
    .unwrap();
    let site = website::create_site(&db, &web, &site).await.unwrap();
    let conf = web.conf_dir.join("zaook-example.conf");
    let old = fs::read(&conf).unwrap();
    let c = sign(&db, p.clone(), web.clone(), request("one"), None)
        .await
        .unwrap();
    let mut wrong = site.clone();
    wrong.domains = vec!["a.b.other.test".into()];
    assert!(c.validate_site(&wrong).is_err());
    for failure in ["-t", "-s"] {
        assert!(
            bind_site(&db, p.clone(), nginx(&dir, failure), c.id, site.id)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&conf).unwrap(), old);
        assert_eq!(
            website::get_site(&db, site.id).await.unwrap().unwrap(),
            site
        );
        assert!(store::load(&db, c.id).await.unwrap().website_ids.is_empty());
    }
    let bound = bind_site(&db, p.clone(), web.clone(), c.id, site.id)
        .await
        .unwrap();
    assert_eq!(bound.website_ids, [site.id]);
    let text = fs::read_to_string(conf).unwrap();
    assert!(text.contains("listen 443 ssl;"));
    assert!(text.contains(&format!("ssl_certificate {};", c.path)));
    assert!(text.contains(&format!("ssl_certificate_key {};", c.key_path)));
    assert_eq!(
        delete_managed(&db, p.clone(), c.id)
            .await
            .unwrap_err()
            .code(),
        "certificate_in_use"
    );
    let old_key = fs::read(&c.key_path).unwrap();
    let old_cert = fs::read(&c.path).unwrap();
    set_auto(&db, c.id, true).await.unwrap();
    assert!(
        renew_one(&db, p.clone(), nginx(&dir, "-t"), c.id, false)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&c.key_path).unwrap(), old_key);
    assert_eq!(fs::read(&c.path).unwrap(), old_cert);
    // 向前平移证书有效期，模拟进入短期证书的自动续签窗口。
    let id = c.id;
    db.with_conn(move |conn| {
        conn.execute(
            "UPDATE ssl_certificates SET valid_from=valid_from-?1,valid_to=valid_to-?1 WHERE id=?2",
            params![13 * DAY, id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    set_auto(&db, id, false).await.unwrap();
    renew_one(&db, p.clone(), web.clone(), id, true)
        .await
        .unwrap();
    assert_eq!(fs::read(&c.key_path).unwrap(), old_key);
    set_auto(&db, id, true).await.unwrap();
    let renewed = renew_one(&db, p.clone(), web.clone(), id, true)
        .await
        .unwrap();
    assert!(fs::read(&c.key_path).unwrap() != old_key);
    assert_eq!(renewed.valid_to - renewed.valid_from, 15 * DAY);
    assert_eq!(renewed.key_type, c.key_type);
    assert_eq!(renewed.id, c.id);
    assert!(renewed.auto_renew);
    assert_eq!(renewed.website_ids, [site.id]);
    let other = sign(&db, p.clone(), web.clone(), request("two"), None)
        .await
        .unwrap();
    bind_site(&db, p.clone(), web, other.id, site.id)
        .await
        .unwrap();
    assert!(store::load(&db, c.id).await.unwrap().website_ids.is_empty());
    delete_managed(&db, p, c.id).await.unwrap();
    db.with_conn(move |conn| {
        conn.execute("DELETE FROM websites WHERE id=?1", [site.id])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        store::load(&db, other.id)
            .await
            .unwrap()
            .website_ids
            .is_empty()
    );
    fs::remove_dir_all(dir).unwrap();
}
