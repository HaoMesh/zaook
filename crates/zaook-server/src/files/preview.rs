use super::*;
use std::{
    io::{Seek, SeekFrom},
    ops::Range,
};

pub struct Preview {
    pub file: File,
    pub mime: &'static str,
    pub disposition: String,
    pub total: u64,
    pub range: Option<Range<u64>>,
}

fn mime(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "pdf" => "application/pdf",
        "txt" | "md" | "markdown" | "json" | "toml" | "yaml" | "yml" | "log" | "csv" | "tsv"
        | "xml" | "html" | "htm" | "css" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "rs" | "sh"
        | "bash" | "zsh" | "py" | "go" | "c" | "cc" | "cpp" | "h" | "hpp" | "java" | "sql"
        | "ini" | "conf" | "env" | "service" | "gitignore" | "lock" | "svg" => {
            "text/plain; charset=utf-8"
        }
        _ => "application/octet-stream",
    }
}

fn disposition(name: &str) -> String {
    if !name.is_ascii() {
        return "inline".into();
    }
    let clean: String = name
        .chars()
        .filter(|c| !c.is_ascii_control() && !matches!(c, '"' | '\\'))
        .collect();
    format!("inline; filename=\"{clean}\"")
}

// 仅处理单段。语法错误返回 None（忽略请求头），合法但无可读字节则返回空区间。
fn byte_range(header: &str, total: u64) -> Option<Range<u64>> {
    fn number(raw: &str) -> Option<u64> {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // HTTP 十进制数不限位数，超长的末端或后缀仍可截到文件边界。
        Some(raw.parse().unwrap_or(u64::MAX))
    }

    let (unit, spec) = header.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    if first.is_empty() {
        return Some(total.saturating_sub(number(last)?)..total);
    }
    let start = number(first)?;
    let end = if last.is_empty() {
        total
    } else {
        let last = number(last)?;
        if last < start {
            return None;
        }
        last.saturating_add(1).min(total)
    };
    Some(start.min(total)..end)
}

pub fn preview(raw: &str, range: Option<&str>) -> Result<Preview, AppError> {
    let path = checked_path(raw)?;
    regular(&fs::symlink_metadata(&path).map_err(io_error)?)?;
    let (mut file, meta) = open_file(&path)?;
    let total = meta.len();
    let range = range.and_then(|value| byte_range(value, total));
    if let Some(bytes) = &range
        && !bytes.is_empty()
        && bytes.start != 0
    {
        file.seek(SeekFrom::Start(bytes.start)).map_err(io_error)?;
    }
    let name = basename(&path)?.to_string_lossy();
    Ok(Preview {
        file,
        mime: mime(&name),
        disposition: disposition(&name),
        total,
        range,
    })
}
