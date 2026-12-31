//! S3（AWS Signature V4 path-style）与 WebDAV 远程备份协议实现。
//!
//! 所有请求均走同步 `ureq`（由上层在 `spawn_blocking` 中调用），带超时与响应体上限，
//! 且任何错误消息都禁止泄露 URL 内嵌凭据、Access Key、密码或 Authorization 头。

use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::{
    Agent, SendBody,
    http::{Method, Request},
};

use crate::{auth::now_unix, error::AppError};

const SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;
const COPY_BUF_LEN: usize = 64 * 1024;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const PROPFIND_BODY: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8"?>"#,
    r#"<d:propfind xmlns:d="DAV:"><d:prop>"#,
    r#"<d:resourcetype/><d:getcontentlength/><d:getlastmodified/>"#,
    r#"</d:prop></d:propfind>"#,
);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct RemoteObject {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct S3Secret {
    pub access_key: String,
    pub secret_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct WebDavConfig {
    pub base_url: String,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct WebDavSecret {
    pub username: String,
    pub password: String,
}

fn bad_arg(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

pub(super) fn validate_http_url(
    raw: &str,
    label: &str,
) -> Result<(String, String, String), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(bad_arg(
            "backup_target_invalid_url",
            format!("{label} 不能为空且长度不能超过 512 个字符"),
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad_arg(
            "backup_target_invalid_url",
            format!("{label} 不能包含空白或控制字符"),
        ));
    }
    let (scheme, rest) = if let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("HTTP://"))
    {
        ("http", rest)
    } else if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
    {
        ("https", rest)
    } else {
        // Case-insensitive scheme check for mixed case like Http:// or Https://
        let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} 仅支持 http:// 或 https://"),
            ));
        };
        if raw_scheme.eq_ignore_ascii_case("http") {
            ("http", rest)
        } else if raw_scheme.eq_ignore_ascii_case("https") {
            ("https", rest)
        } else {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} 仅支持 http:// 或 https://"),
            ));
        }
    };
    if rest.contains(['?', '#', '\\']) {
        return Err(bad_arg(
            "backup_target_invalid_url",
            format!("{label} 不能包含查询参数、锚点或反斜杠"),
        ));
    }
    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(bad_arg(
            "backup_target_invalid_url",
            format!("{label} 主机无效或包含内嵌凭据"),
        ));
    }
    // Reject empty host before port (e.g. "http://:8080")
    let host_part = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_bracket.split_once(']') else {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} IPv6 地址格式无效"),
            ));
        };
        if ipv6.is_empty() || (!tail.is_empty() && !is_valid_port_suffix(tail)) {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} 端口格式无效"),
            ));
        }
        ipv6
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} 主机或端口格式无效"),
            ));
        }
        host
    } else {
        authority
    };
    if host_part.is_empty() {
        return Err(bad_arg(
            "backup_target_invalid_url",
            format!("{label} 缺少主机名"),
        ));
    }
    let base_path = raw_path.trim_end_matches('/');
    for seg in base_path.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err(bad_arg(
                "backup_target_invalid_url",
                format!("{label} 路径不能包含 . 或 .."),
            ));
        }
    }
    let normalized = format!("{scheme}://{authority}{base_path}");
    Ok((normalized, authority.to_string(), base_path.to_string()))
}

fn is_valid_port_suffix(tail: &str) -> bool {
    let Some(port) = tail.strip_prefix(':') else {
        return false;
    };
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn validate_bucket(raw: &str) -> Result<String, AppError> {
    let bucket = raw.trim();
    let bytes = bucket.as_bytes();
    let valid_len = (3..=63).contains(&bytes.len());
    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-');
    let valid_ends = bytes
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !valid_len || !valid_chars || !valid_ends || bucket.contains("..") {
        return Err(bad_arg(
            "backup_target_invalid_bucket",
            "Bucket 名称须为 3-63 位小写字母、数字、点或连字符，且不能包含 .. 或斜杠",
        ));
    }
    Ok(bucket.to_string())
}

pub(super) fn validate_region(raw: &str) -> Result<String, AppError> {
    let region = raw.trim();
    if region.is_empty()
        || region.len() > 64
        || !region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(bad_arg(
            "backup_target_invalid_region",
            "Region 须为 1-64 位字母、数字或连字符",
        ));
    }
    Ok(region.to_string())
}

pub(super) fn validate_prefix(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 256
        || trimmed.starts_with('/')
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(['\\', '?', '#'])
    {
        return Err(bad_arg(
            "backup_target_invalid_prefix",
            "路径前缀不能以 / 开头，不能包含控制字符、反斜杠、? 或 #",
        ));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(bad_arg(
                "backup_target_invalid_prefix",
                "路径前缀不能包含空段、. 或 ..",
            ));
        }
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_object_key(raw: &str, required_prefix: &str) -> Result<String, AppError> {
    let key = raw.trim();
    if key.is_empty()
        || key.len() > 512
        || key.starts_with('/')
        || key.ends_with('/')
        || key.chars().any(char::is_control)
        || key.contains(['\\', '?', '#'])
    {
        return Err(bad_arg("backup_target_invalid_key", "远程对象路径不合法"));
    }
    for seg in key.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(bad_arg(
                "backup_target_invalid_key",
                "远程对象路径不能包含空段、. 或 ..",
            ));
        }
    }
    if !required_prefix.is_empty() && !key.starts_with(&format!("{required_prefix}/")) {
        return Err(bad_arg(
            "backup_target_invalid_key",
            "远程对象路径超出目标前缀范围",
        ));
    }
    Ok(key.to_string())
}

pub(super) fn remote_key_for(prefix: &str, filename: &str) -> String {
    if prefix.is_empty() {
        format!("zaook/{filename}")
    } else {
        format!("{prefix}/zaook/{filename}")
    }
}

pub(super) fn safe_basename(key: &str) -> Result<String, AppError> {
    let name = key.rsplit('/').next().unwrap_or("");
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(bad_arg("backup_target_invalid_key", "远程对象文件名不安全"));
    }
    Ok(name.to_string())
}

// ---------------------------------------------------------------------------
// HMAC-SHA256 & AWS Signature V4
// ---------------------------------------------------------------------------

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub(super) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = sha256_bytes(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let outer_hash = outer.finalize();

    let mut out = [0u8; 32];
    out.copy_from_slice(&outer_hash);
    out
}

pub(super) fn format_amz_datetime(unix_secs: i64) -> (String, String) {
    let secs = unix_secs.max(0);
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    let second = day_secs % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    let date_stamp = format!("{year:04}{m:02}{d:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{minute:02}{second:02}Z");
    (amz_date, date_stamp)
}

pub(super) fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && byte == b'/');
        if keep {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn normalize_header_value(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sign_v4(
    method: &str,
    canonical_uri: &str,
    query_params: &[(&str, &str)],
    headers: &[(&str, &str)],
    payload_sha256: &str,
    access_key: &str,
    secret_key: &str,
    region: &str,
    amz_date: &str,
) -> String {
    let date_stamp = &amz_date[..amz_date.len().min(8)];

    let mut encoded_query: Vec<(String, String)> = query_params
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    encoded_query.sort();
    let canonical_query = encoded_query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let mut norm_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), normalize_header_value(v)))
        .collect();
    norm_headers.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers = norm_headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect::<String>();
    let signed_headers = norm_headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let canonical_hash = hex::encode(sha256_bytes(canonical_request.as_bytes()));

    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_hash}");

    let k_secret = format!("AWS4{secret_key}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

// ---------------------------------------------------------------------------
// Minimal XML parsing & entity decoding
// ---------------------------------------------------------------------------

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn tag_local_name(raw_name: &str) -> &str {
    raw_name.rsplit(':').next().unwrap_or(raw_name)
}

/// Finds the inner slice of the first element whose local tag name matches `target`
/// (case-insensitive, ignoring any XML namespace prefix like `d:` or `D:`).
fn find_element_inner<'a>(xml: &'a str, target: &str) -> Option<(&'a str, &'a str)> {
    let mut cursor = 0;
    while cursor < xml.len() {
        let rel_lt = xml[cursor..].find('<')?;
        let start = cursor + rel_lt;
        let after_lt = &xml[start + 1..];
        if after_lt.starts_with('/') || after_lt.starts_with('?') || after_lt.starts_with('!') {
            let step = after_lt.find('>').map_or(1, |p| p + 2);
            cursor = start + step;
            continue;
        }
        let rel_gt = after_lt.find('>')?;
        let open_inner = &after_lt[..rel_gt];
        let self_closing = open_inner.trim_end().ends_with('/');
        let name_end = open_inner
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(open_inner.len());
        let raw_name = &open_inner[..name_end];
        let content_start = start + 1 + rel_gt + 1;
        if tag_local_name(raw_name).eq_ignore_ascii_case(target) {
            if self_closing {
                return Some(("", &xml[content_start..]));
            }
            if let Some((close_rel, close_len)) = find_matching_close(&xml[content_start..], target)
            {
                let inner = &xml[content_start..content_start + close_rel];
                let rest = &xml[content_start + close_rel + close_len..];
                return Some((inner, rest));
            }
            return None;
        }
        cursor = content_start;
    }
    None
}

fn find_matching_close(xml: &str, target: &str) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut cursor = 0;
    while cursor < xml.len() {
        let rel_lt = xml[cursor..].find('<')?;
        let start = cursor + rel_lt;
        let after_lt = &xml[start + 1..];
        if after_lt.starts_with("!--") {
            let end = after_lt.find("-->").map_or(after_lt.len(), |p| p + 3);
            cursor = start + 1 + end;
            continue;
        }
        if after_lt.starts_with('?') || after_lt.starts_with('!') {
            let end = after_lt.find('>').map_or(after_lt.len(), |p| p + 1);
            cursor = start + 1 + end;
            continue;
        }
        let rel_gt = after_lt.find('>')?;
        let inner = &after_lt[..rel_gt];
        let total_len = 1 + rel_gt + 1;
        if let Some(closing) = inner.strip_prefix('/') {
            let name = closing.trim();
            if tag_local_name(name).eq_ignore_ascii_case(target) {
                depth -= 1;
                if depth == 0 {
                    return Some((start, total_len));
                }
            }
        } else {
            let self_closing = inner.trim_end().ends_with('/');
            if !self_closing {
                let name_end = inner
                    .find(|c: char| c.is_ascii_whitespace() || c == '/')
                    .unwrap_or(inner.len());
                if tag_local_name(&inner[..name_end]).eq_ignore_ascii_case(target) {
                    depth += 1;
                }
            }
        }
        cursor = start + total_len;
    }
    None
}

fn all_elements<'a>(mut xml: &'a str, target: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    while let Some((inner, rest)) = find_element_inner(xml, target) {
        out.push(inner);
        xml = rest;
    }
    out
}

pub(super) fn parse_s3_list_xml(xml: &str) -> Result<Vec<RemoteObject>, AppError> {
    let mut objects = Vec::new();
    for block in all_elements(xml, "Contents") {
        let Some((raw_key, _)) = find_element_inner(block, "Key") else {
            continue;
        };
        let key = decode_xml_entities(raw_key.trim());
        if key.is_empty() || key.ends_with('/') {
            continue;
        }
        let size = find_element_inner(block, "Size")
            .and_then(|(s, _)| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = find_element_inner(block, "LastModified")
            .map(|(s, _)| decode_xml_entities(s.trim()))
            .unwrap_or_default();
        objects.push(RemoteObject {
            key,
            size,
            last_modified,
        });
    }
    Ok(objects)
}

fn extract_href_path(raw_href: &str) -> String {
    let decoded_xml = decode_xml_entities(raw_href.trim());
    let path_only = if let Some(rest) = decoded_xml
        .strip_prefix("http://")
        .or_else(|| decoded_xml.strip_prefix("https://"))
        .or_else(|| decoded_xml.strip_prefix("HTTP://"))
        .or_else(|| decoded_xml.strip_prefix("HTTPS://"))
    {
        match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "/",
        }
    } else {
        decoded_xml.as_str()
    };
    percent_decode_str(path_only)
        .decode_utf8_lossy()
        .into_owned()
}

pub(super) fn parse_webdav_multistatus(
    xml: &str,
    base_path: &str,
    prefix: &str,
) -> (Vec<RemoteObject>, bool) {
    let norm_base = base_path.trim_end_matches('/');
    let norm_prefix = prefix.trim_end_matches('/');
    let expected_zaook_dir = if norm_prefix.is_empty() {
        "zaook".to_string()
    } else {
        format!("{norm_prefix}/zaook")
    };
    let mut objects = Vec::new();
    let mut has_zaook_dir = false;
    let mut seen = BTreeSet::new();

    for block in all_elements(xml, "response") {
        let Some((raw_href, _)) = find_element_inner(block, "href") else {
            continue;
        };
        let href_path = extract_href_path(raw_href);
        let trailing_slash = href_path.ends_with('/');
        let is_collection = find_element_inner(block, "resourcetype")
            .is_some_and(|(rt, _)| find_element_inner(rt, "collection").is_some());

        let rel = if !norm_base.is_empty() {
            if let Some(stripped) = href_path.strip_prefix(norm_base) {
                stripped
            } else {
                continue;
            }
        } else {
            href_path.as_str()
        };
        let rel_trimmed = rel.trim_start_matches('/').trim_end_matches('/');
        if rel_trimmed.is_empty() {
            continue;
        }
        if is_collection || trailing_slash {
            if rel_trimmed == expected_zaook_dir {
                has_zaook_dir = true;
            }
            continue;
        }
        let Ok(key) = validate_object_key(rel_trimmed, norm_prefix) else {
            continue;
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let size = find_element_inner(block, "getcontentlength")
            .and_then(|(s, _)| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = find_element_inner(block, "getlastmodified")
            .map(|(s, _)| decode_xml_entities(s.trim()))
            .unwrap_or_default();
        objects.push(RemoteObject {
            key,
            size,
            last_modified,
        });
    }
    (objects, has_zaook_dir)
}

// ---------------------------------------------------------------------------
// Shared HTTP helpers
// ---------------------------------------------------------------------------

fn build_agent(timeout: Duration) -> Agent {
    Agent::new_with_config(
        Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .allow_non_standard_methods(true)
            .http_status_as_error(false)
            .build(),
    )
}

fn map_transport_error(error: ureq::Error) -> AppError {
    let (status, code, msg) = match error {
        ureq::Error::Timeout(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            "remote_timeout",
            "远程存储请求超时",
        ),
        ureq::Error::Io(e) if e.kind() == io::ErrorKind::TimedOut => (
            StatusCode::GATEWAY_TIMEOUT,
            "remote_timeout",
            "远程存储请求超时",
        ),
        ureq::Error::HostNotFound => (
            StatusCode::BAD_GATEWAY,
            "remote_host_not_found",
            "无法解析远程存储主机地址",
        ),
        ureq::Error::BodyExceedsLimit(_) => (
            StatusCode::BAD_GATEWAY,
            "remote_response_too_large",
            "远程存储响应体超出限制",
        ),
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => (
            StatusCode::BAD_REQUEST,
            "remote_bad_request",
            "远程存储请求地址或参数无效",
        ),
        ureq::Error::Protocol(_) => (
            StatusCode::BAD_GATEWAY,
            "remote_protocol_error",
            "远程存储返回了无效的 HTTP 响应",
        ),
        ureq::Error::Io(_) => (
            StatusCode::BAD_GATEWAY,
            "remote_connection_failed",
            "连接远程存储失败",
        ),
        _ => (
            StatusCode::BAD_GATEWAY,
            "remote_request_failed",
            "远程存储请求失败",
        ),
    };
    AppError::api(status, code, msg)
}

fn map_http_status(code: u16) -> AppError {
    match code {
        401 => AppError::api(
            StatusCode::BAD_GATEWAY,
            "remote_auth_failed",
            "远程认证失败，请检查凭据",
        ),
        403 => AppError::api(
            StatusCode::BAD_GATEWAY,
            "remote_forbidden",
            "远程目标拒绝访问，请检查权限",
        ),
        404 => AppError::api(
            StatusCode::NOT_FOUND,
            "remote_not_found",
            "远程对象或路径不存在",
        ),
        409 => AppError::api(
            StatusCode::CONFLICT,
            "remote_conflict",
            "远程路径冲突，请检查前缀或目录",
        ),
        _ => AppError::api(
            StatusCode::BAD_GATEWAY,
            "remote_http_error",
            format!("远程服务返回异常状态：HTTP {code}"),
        ),
    }
}

fn copy_to_file_hashed(
    mut reader: impl Read,
    dest_file: &mut File,
    max_bytes: u64,
) -> Result<(u64, String), AppError> {
    let mut hash = Sha256::new();
    let mut written = 0u64;
    let mut buf = [0u8; COPY_BUF_LEN];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                AppError::api(
                    StatusCode::GATEWAY_TIMEOUT,
                    "remote_timeout",
                    "下载远程对象超时",
                )
            } else {
                AppError::api(
                    StatusCode::BAD_GATEWAY,
                    "remote_connection_failed",
                    "读取远程对象数据失败",
                )
            }
        })?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > max_bytes {
            return Err(AppError::Validation("远程对象超出大小限制".into()));
        }
        dest_file.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
    }
    dest_file.flush()?;
    Ok((written, hex::encode(hash.finalize())))
}

fn build_request_err() -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "remote_bad_request",
        "无法构造远程存储请求",
    )
}

// ---------------------------------------------------------------------------
// S3 operations (path-style + AWS SigV4)
// ---------------------------------------------------------------------------

fn s3_canonical_base(base_path: &str, bucket: &str) -> String {
    if base_path.is_empty() {
        format!("/{bucket}")
    } else {
        format!("{base_path}/{bucket}")
    }
}

pub(super) fn s3_list(
    cfg: &S3Config,
    secret: &S3Secret,
    max_keys: Option<u32>,
) -> Result<Vec<RemoteObject>, AppError> {
    let (endpoint, host, base_path) = validate_http_url(&cfg.endpoint, "S3 Endpoint")?;
    let bucket = validate_bucket(&cfg.bucket)?;
    let region = validate_region(&cfg.region)?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let canonical_uri = aws_uri_encode(&s3_canonical_base(&base_path, &bucket), false);

    let max_keys_owned = max_keys.map(|n| n.to_string());
    let mut query_params: Vec<(&str, &str)> = vec![("list-type", "2")];
    if !prefix.is_empty() {
        query_params.push(("prefix", &prefix));
    }
    if let Some(mk) = max_keys_owned.as_deref() {
        query_params.push(("max-keys", mk));
    }
    let mut sorted_query: Vec<(String, String)> = query_params
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    sorted_query.sort();
    let qs = sorted_query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let uri = format!("{endpoint}/{bucket}?{qs}");
    let (amz_date, _) = format_amz_datetime(now_unix());
    let auth = sign_v4(
        "GET",
        &canonical_uri,
        &query_params,
        &[
            ("host", &host),
            ("x-amz-content-sha256", EMPTY_SHA256),
            ("x-amz-date", &amz_date),
        ],
        EMPTY_SHA256,
        &secret.access_key,
        &secret.secret_key,
        &region,
        &amz_date,
    );

    let req = Request::builder()
        .method(Method::GET)
        .uri(&uri)
        .header("Host", &host)
        .header("x-amz-content-sha256", EMPTY_SHA256)
        .header("x-amz-date", &amz_date)
        .header("Authorization", &auth)
        .body(SendBody::none())
        .map_err(|_| build_request_err())?;

    let mut resp = build_agent(SHORT_TIMEOUT)
        .run(req)
        .map_err(map_transport_error)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    let xml = resp
        .body_mut()
        .with_config()
        .limit(MAX_XML_BYTES)
        .read_to_string()
        .map_err(map_transport_error)?;
    parse_s3_list_xml(&xml)
}

pub(super) fn s3_test(cfg: &S3Config, secret: &S3Secret) -> Result<String, AppError> {
    let _ = s3_list(cfg, secret, Some(1))?;
    Ok("S3 连接正常（可访问存储桶）".into())
}

pub(super) fn s3_put(
    cfg: &S3Config,
    secret: &S3Secret,
    remote_key: &str,
    file: File,
    size_bytes: u64,
    sha256_hex: &str,
) -> Result<(), AppError> {
    let (endpoint, host, base_path) = validate_http_url(&cfg.endpoint, "S3 Endpoint")?;
    let bucket = validate_bucket(&cfg.bucket)?;
    let region = validate_region(&cfg.region)?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let key = validate_object_key(remote_key, &prefix)?;

    let encoded_key = aws_uri_encode(&key, false);
    let canonical_uri = format!(
        "{}/{encoded_key}",
        aws_uri_encode(&s3_canonical_base(&base_path, &bucket), false)
    );
    let uri = format!("{endpoint}/{bucket}/{encoded_key}");
    let (amz_date, _) = format_amz_datetime(now_unix());
    let auth = sign_v4(
        "PUT",
        &canonical_uri,
        &[],
        &[
            ("host", &host),
            ("x-amz-content-sha256", sha256_hex),
            ("x-amz-date", &amz_date),
        ],
        sha256_hex,
        &secret.access_key,
        &secret.secret_key,
        &region,
        &amz_date,
    );

    let req = Request::builder()
        .method(Method::PUT)
        .uri(&uri)
        .header("Host", &host)
        .header("Content-Length", size_bytes.to_string())
        .header("Content-Type", "application/gzip")
        .header("x-amz-content-sha256", sha256_hex)
        .header("x-amz-date", &amz_date)
        .header("Authorization", &auth)
        .body(SendBody::from_owned_reader(file.take(size_bytes)))
        .map_err(|_| build_request_err())?;

    let resp = build_agent(TRANSFER_TIMEOUT)
        .run(req)
        .map_err(map_transport_error)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    Ok(())
}

pub(super) fn s3_get(
    cfg: &S3Config,
    secret: &S3Secret,
    remote_key: &str,
    dest_file: &mut File,
    max_bytes: u64,
) -> Result<(u64, String), AppError> {
    let (endpoint, host, base_path) = validate_http_url(&cfg.endpoint, "S3 Endpoint")?;
    let bucket = validate_bucket(&cfg.bucket)?;
    let region = validate_region(&cfg.region)?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let key = validate_object_key(remote_key, &prefix)?;

    let encoded_key = aws_uri_encode(&key, false);
    let canonical_uri = format!(
        "{}/{encoded_key}",
        aws_uri_encode(&s3_canonical_base(&base_path, &bucket), false)
    );
    let uri = format!("{endpoint}/{bucket}/{encoded_key}");
    let (amz_date, _) = format_amz_datetime(now_unix());
    let auth = sign_v4(
        "GET",
        &canonical_uri,
        &[],
        &[
            ("host", &host),
            ("x-amz-content-sha256", EMPTY_SHA256),
            ("x-amz-date", &amz_date),
        ],
        EMPTY_SHA256,
        &secret.access_key,
        &secret.secret_key,
        &region,
        &amz_date,
    );

    let req = Request::builder()
        .method(Method::GET)
        .uri(&uri)
        .header("Host", &host)
        .header("x-amz-content-sha256", EMPTY_SHA256)
        .header("x-amz-date", &amz_date)
        .header("Authorization", &auth)
        .body(SendBody::none())
        .map_err(|_| build_request_err())?;

    let mut resp = build_agent(TRANSFER_TIMEOUT)
        .run(req)
        .map_err(map_transport_error)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    copy_to_file_hashed(resp.body_mut().as_reader(), dest_file, max_bytes)
}

// ---------------------------------------------------------------------------
// WebDAV operations (Basic Auth)
// ---------------------------------------------------------------------------

fn basic_auth(secret: &WebDavSecret) -> String {
    let raw = format!("{}:{}", secret.username, secret.password);
    format!("Basic {}", STANDARD.encode(raw.as_bytes()))
}

fn webdav_propfind(
    agent: &Agent,
    base_url: &str,
    base_path: &str,
    prefix: &str,
    sub_path: &str,
    auth: &str,
) -> Result<(Vec<RemoteObject>, bool), AppError> {
    let uri = if sub_path.is_empty() {
        format!("{base_url}/")
    } else {
        format!("{base_url}/{}/", aws_uri_encode(sub_path, false))
    };
    let method = Method::from_bytes(b"PROPFIND").map_err(|_| build_request_err())?;
    let req = Request::builder()
        .method(method)
        .uri(&uri)
        .header("Authorization", auth)
        .header("Depth", "1")
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(SendBody::from_owned_reader(io::Cursor::new(
            PROPFIND_BODY.as_bytes(),
        )))
        .map_err(|_| build_request_err())?;

    let mut resp = agent.run(req).map_err(map_transport_error)?;
    let status = resp.status().as_u16();
    if status != 207 && !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    let xml = resp
        .body_mut()
        .with_config()
        .limit(MAX_XML_BYTES)
        .read_to_string()
        .map_err(map_transport_error)?;
    Ok(parse_webdav_multistatus(&xml, base_path, prefix))
}

pub(super) fn webdav_test(cfg: &WebDavConfig, secret: &WebDavSecret) -> Result<String, AppError> {
    let (base_url, _, base_path) = validate_http_url(&cfg.base_url, "WebDAV 地址")?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let auth = basic_auth(secret);
    let agent = build_agent(SHORT_TIMEOUT);
    let _ = webdav_propfind(&agent, &base_url, &base_path, &prefix, &prefix, &auth)?;
    Ok("WebDAV 连接正常（PROPFIND 成功）".into())
}

pub(super) fn webdav_list(
    cfg: &WebDavConfig,
    secret: &WebDavSecret,
) -> Result<Vec<RemoteObject>, AppError> {
    let (base_url, _, base_path) = validate_http_url(&cfg.base_url, "WebDAV 地址")?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let auth = basic_auth(secret);
    let agent = build_agent(SHORT_TIMEOUT);
    let (mut items, has_zaook_dir) =
        webdav_propfind(&agent, &base_url, &base_path, &prefix, &prefix, &auth)?;
    if has_zaook_dir {
        let zaook_sub = if prefix.is_empty() {
            "zaook".to_string()
        } else {
            format!("{prefix}/zaook")
        };
        let (nested, _) =
            webdav_propfind(&agent, &base_url, &base_path, &prefix, &zaook_sub, &auth)?;
        let mut seen: BTreeSet<String> = items.iter().map(|o| o.key.clone()).collect();
        for obj in nested {
            if seen.insert(obj.key.clone()) {
                items.push(obj);
            }
        }
    }
    Ok(items)
}

fn webdav_mkcol_parents(agent: &Agent, base_url: &str, remote_key: &str, auth: &str) {
    let Some((parent, _)) = remote_key.rsplit_once('/') else {
        return;
    };
    let Ok(method) = Method::from_bytes(b"MKCOL") else {
        return;
    };
    let mut current = String::new();
    for seg in parent.split('/').filter(|s| !s.is_empty()) {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(seg);
        let uri = format!("{base_url}/{}/", aws_uri_encode(&current, false));
        let Ok(req) = Request::builder()
            .method(method.clone())
            .uri(&uri)
            .header("Authorization", auth)
            .body(SendBody::none())
        else {
            return;
        };
        let _ = agent.run(req);
    }
}

fn webdav_put_once(
    agent: &Agent,
    uri: &str,
    auth: &str,
    file_path: &Path,
    size_bytes: u64,
) -> Result<u16, AppError> {
    let file = File::open(file_path)?;
    let req = Request::builder()
        .method(Method::PUT)
        .uri(uri)
        .header("Authorization", auth)
        .header("Content-Length", size_bytes.to_string())
        .header("Content-Type", "application/gzip")
        .body(SendBody::from_owned_reader(file.take(size_bytes)))
        .map_err(|_| build_request_err())?;
    let resp = agent.run(req).map_err(map_transport_error)?;
    Ok(resp.status().as_u16())
}

pub(super) fn webdav_put(
    cfg: &WebDavConfig,
    secret: &WebDavSecret,
    remote_key: &str,
    file_path: &Path,
    size_bytes: u64,
) -> Result<(), AppError> {
    let (base_url, _, _) = validate_http_url(&cfg.base_url, "WebDAV 地址")?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let key = validate_object_key(remote_key, &prefix)?;
    let auth = basic_auth(secret);
    let uri = format!("{base_url}/{}", aws_uri_encode(&key, false));
    let agent = build_agent(TRANSFER_TIMEOUT);

    let mut status = webdav_put_once(&agent, &uri, &auth, file_path, size_bytes)?;
    if status == 404 || status == 409 {
        webdav_mkcol_parents(&agent, &base_url, &key, &auth);
        status = webdav_put_once(&agent, &uri, &auth, file_path, size_bytes)?;
    }
    if !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    Ok(())
}

pub(super) fn webdav_get(
    cfg: &WebDavConfig,
    secret: &WebDavSecret,
    remote_key: &str,
    dest_file: &mut File,
    max_bytes: u64,
) -> Result<(u64, String), AppError> {
    let (base_url, _, _) = validate_http_url(&cfg.base_url, "WebDAV 地址")?;
    let prefix = validate_prefix(&cfg.prefix)?;
    let key = validate_object_key(remote_key, &prefix)?;
    let auth = basic_auth(secret);
    let uri = format!("{base_url}/{}", aws_uri_encode(&key, false));

    let req = Request::builder()
        .method(Method::GET)
        .uri(&uri)
        .header("Authorization", &auth)
        .body(SendBody::none())
        .map_err(|_| build_request_err())?;

    let mut resp = build_agent(TRANSFER_TIMEOUT)
        .run(req)
        .map_err(map_transport_error)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(map_http_status(status));
    }
    copy_to_file_hashed(resp.body_mut().as_reader(), dest_file, max_bytes)
}
