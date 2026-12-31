use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Cleared {
    pub access_bytes: u64,
    pub error_bytes: u64,
}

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

fn open_log(path: &Path) -> Result<(Option<File>, u64), AppError> {
    let file = match OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((None, 0)),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ELOOP | libc::EISDIR | libc::ENXIO)
            ) =>
        {
            return Err(invalid("website_log_path", "站点日志不是普通文件"));
        }
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("website_log_path", "站点日志不是普通文件"));
    }
    Ok((Some(file), metadata.len()))
}

/// 原地截断站点访问与错误日志，返回清理前各自字节数。
/// 先校验并打开两个固定路径再截断，任一路径非法时均不改动任何文件；
/// 不删除或重命名文件，避免 Nginx 持有旧 fd 继续写入未链接文件。
pub(super) fn clear(dir: &Path, id: i64) -> Result<Cleared, AppError> {
    let (access, access_bytes) = open_log(&dir.join(format!("zaook-{id}-access.log")))?;
    let (error, error_bytes) = open_log(&dir.join(format!("zaook-{id}-error.log")))?;
    if let Some(file) = access {
        file.set_len(0)?;
    }
    if let Some(file) = error {
        file.set_len(0)?;
    }
    Ok(Cleared {
        access_bytes,
        error_bytes,
    })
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
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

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

    #[test]
    fn clear_truncates_both_logs_in_place_and_returns_original_sizes() {
        let dir = super::super::tests::temp_dir("logs-clear");
        let access = dir.join("zaook-12-access.log");
        let error = dir.join("zaook-12-error.log");
        let access_text = "127.0.0.1 - - [t] \"GET / HTTP/1.1\" 200 32 \"-\" \"curl\"\n";
        let error_text = "2027/01/01 error line\n";
        fs::write(&access, access_text).unwrap();
        fs::write(&error, error_text).unwrap();
        let before = (
            fs::metadata(&access).unwrap().ino(),
            fs::metadata(&error).unwrap().ino(),
        );

        let cleared = clear(&dir, 12).unwrap();
        assert_eq!(
            cleared,
            Cleared {
                access_bytes: access_text.len() as u64,
                error_bytes: error_text.len() as u64,
            }
        );
        assert_eq!(fs::read(&access).unwrap(), b"");
        assert_eq!(fs::read(&error).unwrap(), b"");
        assert_eq!(
            (
                fs::metadata(&access).unwrap().ino(),
                fs::metadata(&error).unwrap().ino()
            ),
            before,
            "files must be truncated in place, not replaced"
        );
        assert_eq!(read(&dir, 12).unwrap().access, Vec::<String>::new());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_treats_missing_logs_as_empty() {
        let dir = super::super::tests::temp_dir("logs-clear-missing");
        let error = dir.join("zaook-13-error.log");
        fs::write(&error, "only error\n").unwrap();

        let cleared = clear(&dir, 13).unwrap();
        assert_eq!(
            cleared,
            Cleared {
                access_bytes: 0,
                error_bytes: "only error\n".len() as u64,
            }
        );
        assert!(!dir.join("zaook-13-access.log").exists());
        assert_eq!(fs::read(&error).unwrap(), b"");
        assert_eq!(clear(&dir, 14).unwrap(), Cleared::default());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_refuses_symlinks_and_directories_without_touching_targets() {
        let dir = super::super::tests::temp_dir("logs-clear-unsafe");
        let outside = dir.join("outside.log");
        let outside_text = "must stay intact\n";
        fs::write(&outside, outside_text).unwrap();
        let access = dir.join("zaook-15-access.log");
        let error = dir.join("zaook-15-error.log");
        symlink(&outside, &access).unwrap();
        fs::create_dir(&error).unwrap();

        let err = clear(&dir, 15).unwrap_err();
        assert_eq!(err.code(), "website_log_path");
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(fs::read_to_string(&outside).unwrap(), outside_text);
        assert_eq!(fs::read_link(&access).unwrap(), outside);
        assert!(error.is_dir());

        // A symlinked error log is also rejected even when access log is regular.
        fs::remove_file(&access).unwrap();
        fs::remove_dir(&error).unwrap();
        fs::write(&access, "access kept\n").unwrap();
        symlink(&outside, &error).unwrap();
        assert_eq!(clear(&dir, 15).unwrap_err().code(), "website_log_path");
        assert_eq!(fs::read_to_string(&access).unwrap(), "access kept\n");
        assert_eq!(fs::read_to_string(&outside).unwrap(), outside_text);
        fs::remove_dir_all(dir).unwrap();
    }
}
