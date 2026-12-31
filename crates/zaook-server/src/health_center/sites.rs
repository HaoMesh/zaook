//! HTTP status of panel-managed virtual hosts, not a public availability test.
//! Never resolve a domain, use a proxy, follow a redirect or fetch the body.
use std::{
    fs::OpenOptions,
    io::Read,
    net::Ipv4Addr,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures_util::{StreamExt, stream};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

use crate::{
    api::AppState,
    website::{self, Website, WebsitePaths},
};

use super::{Finding, unknown};

const LIMIT: i64 = 8;

pub(super) async fn inspect(state: &AppState, scope: Option<&[String]>) -> Finding {
    let scope_json = scope.map(|ids| serde_json::to_string(ids).expect("string list serializes"));
    // Apply the same name-or-domain scope as /websites before taking a
    // sample. Never let hidden sites displace authorized entries.
    let sites = state
        .db
        .with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM websites w WHERE enabled = 1 AND (\
             ?1 IS NULL OR name IN (SELECT value FROM json_each(?1)) OR EXISTS (\
             SELECT 1 FROM json_each(w.domains) WHERE value IN (SELECT value FROM json_each(?1)))) \
             ORDER BY id LIMIT ?2",
            )?;
            let rows =
                stmt.query_map(rusqlite::params![scope_json, LIMIT], website::row_to_site)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await;
    let Ok(sites) = sites else {
        return unknown("无法读取已授权的网站配置。");
    };
    if sites.is_empty() {
        return unknown("当前授权范围内没有已启用的网站。");
    }
    let paths = WebsitePaths::from_env();
    let count = sites.len();
    let mut results = [0_usize; 5];
    let mut skipped = 0;
    let mut targets = Vec::with_capacity(count);
    for site in sites {
        if let Some(host) = target_host(&site, scope) {
            targets.push((host.to_owned(), site));
        } else {
            skipped += 1;
        }
    }
    // Refuse stale or hand-edited vhosts rather than sending a request to
    // an arbitrary loopback port just because an old database row exists.
    let Ok(targets) = tokio::task::spawn_blocking(move || {
        targets.retain(|(_, site)| managed(&paths, site));
        targets
    })
    .await
    else {
        return unknown("无法核对本机站点配置。");
    };
    let mut pending = stream::iter(targets)
        .map(|(host, site)| async move {
            timeout(
                Duration::from_millis(1200),
                request(&host, site.listen_port, !site.ssl_cert.is_empty()),
            )
            .await
            .ok()
            .flatten()
        })
        .buffer_unordered(4);
    while let Some(code) = pending.next().await {
        let bucket = code.map_or(4, |n| usize::from(n / 100 - 2));
        results[bucket] += 1;
    }
    let [success, redirect, client, server, unavailable] = results;
    let unmatched = count - skipped - results.iter().sum::<usize>();
    let status = if server > 0 {
        "critical"
    } else if client > 0 {
        "warning"
    } else if unavailable + skipped + unmatched > 0 {
        "unknown"
    } else {
        "ok"
    };
    let detail = format!(
        "本机回环 HEAD / 抽样 {count} 站（最多 {LIMIT}）：2xx {success}、3xx {redirect}、4xx {client}、5xx {server}，未获状态 {unavailable}，配置不符 {unmatched}，非静态或无有效主机名跳过 {skipped}。不跟随跳转。"
    );
    (status, detail)
}

fn target_host<'a>(site: &'a Website, scope: Option<&[String]>) -> Option<&'a str> {
    let settings = &site.settings;
    // A local reverse proxy or PHP handler could proxy a HEAD request off-host.
    if !site.enabled
        || site.listen_port == 0
        || site.kind != "static"
        || !settings.proxies.is_empty()
        || !settings.php_fpm.is_empty()
        || !settings.rewrite.is_empty()
        || !settings.extra.is_empty()
        || site.name.is_empty()
        || !site
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let allowed = |name: &str| scope.is_none_or(|ids| ids.iter().any(|id| id == name));
    let by_name = allowed(&site.name);
    site.domains.iter().map(String::as_str).find(|host| {
        (by_name || allowed(host))
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    })
}

fn managed(paths: &WebsitePaths, site: &Website) -> bool {
    let path = paths.conf_dir.join(format!("zaook-{}.conf", site.name));
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 128 * 1024)
    {
        return false;
    }
    let mut config = String::new();
    file.take(128 * 1024 + 1)
        .read_to_string(&mut config)
        .is_ok()
        && config == website::render_config(site)
}

static TLS: LazyLock<Option<TlsConnector>> = LazyLock::new(|| {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    #[allow(deprecated)] // Use the same explicit ring provider as IMAP and LDAP.
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Some(TlsConnector::from(Arc::new(config)))
});

async fn request(host: &str, port: u16, tls: bool) -> Option<u16> {
    let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
    if tls {
        let name = ServerName::try_from(host.to_owned()).ok()?;
        let stream = TLS.as_ref()?.connect(name, socket).await.ok()?;
        head(stream, host).await
    } else {
        head(socket, host).await
    }
}

async fn head(mut socket: impl AsyncRead + AsyncWrite + Unpin, host: &str) -> Option<u16> {
    socket
        .write_all(
            format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .ok()?;
    socket.flush().await.ok()?;
    let mut line = String::new();
    BufReader::new(socket.take(1024))
        .read_line(&mut line)
        .await
        .ok()?;
    status_line(&line)
}

fn status_line(line: &str) -> Option<u16> {
    let line = line.strip_suffix("\r\n")?;
    let (version, rest) = line.split_once(' ')?;
    let (code, _) = rest.split_once(' ')?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") || code.len() != 3 {
        return None;
    }
    code.parse::<u16>()
        .ok()
        .filter(|code| (200..600).contains(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_concrete_authorized_static_hosts_can_be_probed() {
        let mut site = Website {
            id: 1,
            name: "site".into(),
            domains: vec!["*.test".into(), "private.test".into(), "public.test".into()],
            kind: "static".into(),
            root_dir: "/srv/web".into(),
            upstream: String::new(),
            listen_port: 80,
            ssl_cert: String::new(),
            ssl_key: String::new(),
            enabled: true,
            settings: Default::default(),
            created_at: 0,
            updated_at: 0,
        };
        assert_eq!(
            target_host(&site, Some(&["public.test".into()])),
            Some("public.test")
        );
        assert!(target_host(&site, Some(&["*.test".into()])).is_none());
        assert!(target_host(&site, Some(&[])).is_none());
        site.kind = "proxy".into();
        assert!(target_host(&site, None).is_none());
        site.kind = "static".into();
        site.domains = vec!["host\r\nX: private".into()];
        assert!(target_host(&site, None).is_none());
    }

    #[test]
    fn only_complete_final_status_lines_supply_evidence() {
        assert_eq!(status_line("HTTP/1.1 302 private\r\n"), Some(302));
        assert_eq!(status_line("HTTP/1.0 503 Unavailable\r\n"), Some(503));
        for bad in [
            "HTTP/1.1 100 Continue\r\n",
            "HTTP/1.1 200 truncated",
            "HTTP/1.1 600 bad\r\n",
            "other 200 ok\r\n",
        ] {
            assert_eq!(status_line(bad), None);
        }
    }
}
