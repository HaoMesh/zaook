use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{ErrorKind, Read, Seek, SeekFrom},
    net::IpAddr,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use super::{AppError, invalid};
use serde::Serialize;

const MAX_BYTES: u64 = 256 * 1024;
const MAX_LINES: usize = 200;
const MAX_BLOCKED_IPS: usize = 10;

#[derive(Default, Serialize)]
pub(super) struct Traffic {
    pub requests: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct BlockedIp {
    pub ip: String,
    pub hits: u64,
    pub last_status: u16,
}

#[derive(Serialize)]
pub(super) struct Logs {
    pub access: Vec<String>,
    pub error: Vec<String>,
    pub traffic: BTreeMap<u16, Traffic>,
    pub blocked_ips: Vec<BlockedIp>,
}

fn tail(path: &Path) -> Result<Vec<String>, AppError> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("website_log_path", "站点日志不是普通文件"));
    }
    let size = metadata.len().min(MAX_BYTES);
    let mut bytes = Vec::with_capacity(size as usize);
    file.seek(SeekFrom::Start(metadata.len() - size))?;
    file.take(size).read_to_end(&mut bytes)?;
    // Skip partial records at both ends, including a concurrent append.
    let start = if metadata.len() > size {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    if start >= end {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&bytes[start..end]);
    let mut lines: Vec<_> = text
        .lines()
        .rev()
        .take(MAX_LINES)
        .map(str::to_owned)
        .collect();
    lines.reverse();
    Ok(lines)
}

fn combined(line: &str) -> Option<(u16, u64)> {
    let (_, request) = line.split_once("] \"")?;
    let (_, fields) = request.split_once("\" ")?;
    let mut fields = fields.split_ascii_whitespace();
    let code = fields.next()?.parse().ok()?;
    let bytes = match fields.next()? {
        "-" => 0,
        n => n.parse().ok()?,
    };
    (100..600).contains(&code).then_some((code, bytes))
}

fn client_ip(line: &str) -> Option<String> {
    let token = line.split_ascii_whitespace().next()?;
    token.parse::<IpAddr>().ok().map(|ip| ip.to_string())
}

pub(super) fn read(dir: &Path, id: i64) -> Result<Logs, AppError> {
    let access = tail(&dir.join(format!("zaook-{id}-access.log")))?;
    let error = tail(&dir.join(format!("zaook-{id}-error.log")))?;
    let mut traffic = BTreeMap::<u16, Traffic>::new();
    let mut offenders = BTreeMap::<String, (u64, u16)>::new();
    for line in &access {
        let Some((status, bytes)) = combined(line) else {
            continue;
        };
        let bucket = traffic.entry(status).or_default();
        bucket.requests += 1;
        bucket.bytes = bucket.bytes.saturating_add(bytes);
        if matches!(status, 403 | 405 | 429)
            && let Some(ip) = client_ip(line)
        {
            let entry = offenders.entry(ip).or_insert((0, status));
            entry.0 += 1;
            entry.1 = status;
        }
    }
    let mut blocked_ips: Vec<BlockedIp> = offenders
        .into_iter()
        .map(|(ip, (hits, last_status))| BlockedIp {
            ip,
            hits,
            last_status,
        })
        .collect();
    blocked_ips.sort_by(|a, b| b.hits.cmp(&a.hits).then_with(|| a.ip.cmp(&b.ip)));
    blocked_ips.truncate(MAX_BLOCKED_IPS);
    Ok(Logs {
        access,
        error,
        traffic,
        blocked_ips,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn bounded_tail_counts_combined_records_and_refuses_links() {
        let dir = super::super::tests::temp_dir("logs");
        let access = dir.join("zaook-7-access.log");
        let ok = "127.0.0.1 - - [time] \"GET / HTTP/1.1\" 200 32 \"-\" \"agent\"\n";
        let missing = "127.0.0.1 - - [time] \"GET /a HTTP/1.1\" 404 - \"-\" \"agent\"\n";
        fs::write(
            &access,
            format!(
                "{}\n{}{missing}broken\npartial",
                "x".repeat(MAX_BYTES as usize),
                ok.repeat(210)
            ),
        )
        .unwrap();
        let data = read(&dir, 7).unwrap();
        assert_eq!(data.access.len(), MAX_LINES);
        assert_eq!(data.traffic[&200].requests, 198);
        assert_eq!(data.traffic[&200].bytes, 198 * 32);
        assert_eq!(data.traffic[&404].requests, 1);
        assert_eq!(data.traffic[&404].bytes, 0);
        assert!(data.error.is_empty());
        let error = dir.join("zaook-7-error.log");
        fs::write(&error, "warn\nerror\n").unwrap();
        assert_eq!(read(&dir, 7).unwrap().error, ["warn", "error"]);
        fs::remove_file(&error).unwrap();
        symlink(&access, &error).unwrap();
        assert!(read(&dir, 7).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn aggregates_top_blocked_ips_for_waf_and_rate_limit_statuses() {
        let dir = super::super::tests::temp_dir("blocked-ips");
        let access = dir.join("zaook-9-access.log");
        let content = concat!(
            "203.0.113.10 - - [t] \"GET /?q=union+select HTTP/1.1\" 403 146 \"-\" \"curl\"\n",
            "203.0.113.10 - - [t] \"TRACE / HTTP/1.1\" 405 150 \"-\" \"curl\"\n",
            "203.0.113.10 - - [t] \"GET / HTTP/1.1\" 429 162 \"-\" \"curl\"\n",
            "198.51.100.5 - - [t] \"GET /.env HTTP/1.1\" 403 146 \"-\" \"bot\"\n",
            "198.51.100.5 - - [t] \"GET /ok HTTP/1.1\" 200 64 \"-\" \"bot\"\n",
            "not-an-ip - - [t] \"GET /.env HTTP/1.1\" 403 146 \"-\" \"bot\"\n"
        );
        fs::write(&access, content).unwrap();
        let data = read(&dir, 9).unwrap();
        assert_eq!(
            data.blocked_ips,
            vec![
                BlockedIp {
                    ip: "203.0.113.10".into(),
                    hits: 3,
                    last_status: 429,
                },
                BlockedIp {
                    ip: "198.51.100.5".into(),
                    hits: 1,
                    last_status: 403,
                },
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
