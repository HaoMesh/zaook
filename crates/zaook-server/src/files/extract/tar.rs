//! 第一遍只解析和校验。记录解压后偏移，写入时不再解释任何归档路径或类型。
use super::*;
use std::path::Component;

const PATH_LIMIT: usize = 4096;
const PAX_LIMIT: u64 = 64 * 1024;
const METADATA_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) struct Member {
    pub path: PathBuf,
    pub dir: bool,
    pub offset: u64,
    pub size: u64,
    pub mode: u32,
}

fn octal(field: &[u8]) -> Result<u64, AppError> {
    let digits = std::str::from_utf8(field)
        .map_err(|_| corrupt())?
        .trim_start_matches(' ')
        .trim_end_matches([' ', '\0']);
    if !digits.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return Err(corrupt());
    }
    u64::from_str_radix(digits, 8).map_err(|_| corrupt())
}

fn text(field: &[u8]) -> Result<&str, AppError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    if field[end..].iter().any(|&b| b != 0) {
        return Err(unsupported());
    }
    std::str::from_utf8(&field[..end]).map_err(|_| unsupported())
}

fn relative(raw: &str, dir: bool) -> Result<PathBuf, AppError> {
    if raw.is_empty()
        || raw.len() > PATH_LIMIT
        || raw.starts_with('/')
        || raw.contains(['\0', '\\'])
        || (!dir && (raw.ends_with('/') || raw.ends_with("/.")))
    {
        return Err(unsupported());
    }
    let mut path = PathBuf::new();
    for part in Path::new(raw).components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(name) => {
                let bytes = name.as_bytes();
                if bytes.len() > 255
                    || (bytes[0].is_ascii_alphabetic() && bytes.get(1) == Some(&b':'))
                {
                    return Err(unsupported());
                }
                path.push(name);
            }
            _ => return Err(unsupported()),
        }
    }
    // tar -C dir ... . 常含有一个表示目标目录自身的 "./" 条目。
    if !dir && path.as_os_str().is_empty() {
        return Err(unsupported());
    }
    Ok(path)
}

fn header_path(block: &[u8; 512], dir: bool) -> Result<PathBuf, AppError> {
    let name = text(&block[..100])?;
    let prefix = text(&block[345..500])?;
    if name.is_empty() || name.starts_with('/') {
        return Err(unsupported());
    }
    if prefix.is_empty() {
        relative(name, dir)
    } else {
        relative(&format!("{prefix}/{name}"), dir)
    }
}

#[derive(Default)]
struct Pax {
    path: Option<String>,
    size: Option<u64>,
}

// POSIX 记录的十进制长度包含长度字段本身、空格和末尾换行。
fn pax(mut data: &[u8], global: bool) -> Result<Pax, AppError> {
    let mut fields = Pax::default();
    while !data.is_empty() {
        let space = data.iter().position(|&b| b == b' ').ok_or_else(corrupt)?;
        let len = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(corrupt)?;
        if len <= space + 1 || len > data.len() || data[len - 1] != b'\n' {
            return Err(corrupt());
        }
        let (key, value) = std::str::from_utf8(&data[space + 1..len - 1])
            .ok()
            .and_then(|s| s.split_once('='))
            .ok_or_else(corrupt)?;
        match key {
            "path" if !global && fields.path.is_none() => {
                if value.len() > PATH_LIMIT {
                    return Err(unsupported());
                }
                fields.path = Some(value.to_owned());
            }
            "size" if !global && fields.size.is_none() => {
                fields.size = Some(value.parse().map_err(|_| corrupt())?);
            }
            "mtime" | "atime" | "ctime" | "uid" | "gid" | "uname" | "gname" | "comment" => {}
            _ => return Err(unsupported()),
        }
        data = &data[len..];
    }
    Ok(fields)
}

pub(super) fn skip(input: &mut impl Read, size: u64) -> Result<(), AppError> {
    if io::copy(&mut input.take(size), &mut io::sink()).map_err(|_| corrupt())? != size {
        return Err(corrupt());
    }
    Ok(())
}

// 至少两个全零结束块，之后只能有完整的全零填充块。读到 EOF 也会检查 gzip CRC。
fn finish(input: &mut impl Read, mut metadata: u64) -> Result<(), AppError> {
    let mut buf = [0; 8192];
    let mut tail = 0;
    loop {
        let n = input.read(&mut buf).map_err(|_| corrupt())?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().any(|&b| b != 0) {
            return Err(corrupt());
        }
        tail += n;
        metadata += n as u64;
        if metadata > METADATA_LIMIT {
            return Err(too_large());
        }
    }
    if tail < 512 || tail % 512 != 0 {
        return Err(corrupt());
    }
    Ok(())
}

pub(super) fn scan(mut input: impl Read) -> Result<Vec<Member>, AppError> {
    let mut members = Vec::new();
    let mut pending = None;
    let mut bytes = 0;
    let mut offset = 0;
    let mut count = 0;
    loop {
        let mut block = [0; 512];
        input.read_exact(&mut block).map_err(|_| corrupt())?;
        offset += 512;
        if block == [0; 512] {
            if pending.is_some() {
                return Err(corrupt());
            }
            finish(&mut input, offset - bytes)?;
            return Ok(members);
        }
        count += 1;
        if count > ENTRY_LIMIT || offset - bytes > METADATA_LIMIT {
            return Err(too_large());
        }
        let checksum = octal(&block[148..156])?;
        block[148..156].fill(b' ');
        if block.iter().map(|&b| u64::from(b)).sum::<u64>() != checksum {
            return Err(corrupt());
        }
        let flag = block[156];
        let size = octal(&block[124..136])?;
        if matches!(flag, b'x' | b'g') {
            header_path(&block, false)?;
            if pending.is_some() || size == 0 {
                return Err(corrupt());
            }
            if size > PAX_LIMIT {
                return Err(too_large());
            }
            let mut data = vec![0; size as usize];
            input.read_exact(&mut data).map_err(|_| corrupt())?;
            let fields = pax(&data, flag == b'g')?;
            if flag == b'x' {
                pending = Some(fields);
            }
            skip(&mut input, size.next_multiple_of(512) - size)?;
            offset += size.next_multiple_of(512);
            continue;
        }
        let dir = match flag {
            0 | b'0' => false,
            b'5' => true,
            _ => return Err(unsupported()),
        };
        let mut path = header_path(&block, dir)?;
        let overrides = pending.take().unwrap_or_default();
        if let Some(name) = overrides.path {
            path = relative(&name, dir)?;
        }
        let size = overrides.size.unwrap_or(size);
        if dir && size != 0 {
            return Err(corrupt());
        }
        if size > EXTRACT_LIMIT - bytes {
            return Err(too_large());
        }
        let mode = octal(&block[100..108])? as u32 & 0o777;
        members.push(Member {
            path,
            dir,
            offset,
            size,
            mode: if mode == 0 { 0o644 } else { mode },
        });
        bytes += size;
        let padded = size.next_multiple_of(512);
        skip(&mut input, padded)?;
        offset += padded;
    }
}
