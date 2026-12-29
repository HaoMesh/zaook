use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{ErrorKind, Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use super::{AppError, invalid};
use serde::Serialize;

const MAX_BYTES: u64 = 256 * 1024;
const MAX_LINES: usize = 200;

#[derive(Default, Serialize)]
pub(super) struct Traffic {
    pub requests: u64,
    pub bytes: u64,
}

#[derive(Serialize)]
pub(super) struct Logs {
    pub access: Vec<String>,
    pub error: Vec<String>,
    pub traffic: BTreeMap<u16, Traffic>,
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

pub(super) fn read(dir: &Path, id: i64) -> Result<Logs, AppError> {
    let access = tail(&dir.join(format!("zaook-{id}-access.log")))?;
    let error = tail(&dir.join(format!("zaook-{id}-error.log")))?;
    let mut traffic = BTreeMap::<u16, Traffic>::new();
    for (status, bytes) in access.iter().filter_map(|line| combined(line)) {
        let bucket = traffic.entry(status).or_default();
        bucket.requests += 1;
        bucket.bytes = bucket.bytes.saturating_add(bytes);
    }
    Ok(Logs {
        access,
        error,
        traffic,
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
}
