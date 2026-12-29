//! MIME 解析：仅抽取 `text/plain`，HTML-only 邮件降级为纯文本。
//!
//! 首版不渲染 HTML、不加载远程图片、不引入 WebView 或 HTML 净化库；
//! 所有字符集解码由 `mail-parser` 的 `full_encoding` 完成（UTF-8 / GBK / Shift_JIS 等）。

use mail_parser::MessageParser;

use super::model::{HeaderInfo, ParsedAttachment, ParsedMessage};
use super::{MAX_ATTACHMENT_BYTES, MAX_BODY_BYTES};

/// 解析原始 RFC822 邮件，返回纯文本正文与附件列表。
pub fn parse_raw(raw: &[u8]) -> ParsedMessage {
    let Some(msg) = MessageParser::new().parse(raw) else {
        return ParsedMessage {
            body_text: String::new(),
            attachments: Vec::new(),
        };
    };
    let plain = msg
        .text_bodies()
        .map(|cow| cow.into_owned())
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let body_text = if plain.trim().is_empty() {
        let html = msg
            .html_bodies()
            .map(|cow| cow.into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        html_to_plain(&html)
    } else {
        plain
    };
    let body_text = body_text.chars().take(MAX_BODY_BYTES / 3).collect();

    let mut attachments = Vec::new();
    for part in msg.attachments() {
        let filename = part
            .attachment_name()
            .map(super::model::sanitize_filename)
            .unwrap_or_else(|| "attachment".into());
        let mime = part
            .content_type()
            .map(|ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("octet-stream")))
            .unwrap_or_else(|| "application/octet-stream".into());
        let cid = part
            .content_id()
            .unwrap_or("")
            .trim_matches('<')
            .trim_matches('>')
            .to_string();
        let data = part.decoded().into_owned();
        if data.len() > MAX_ATTACHMENT_BYTES {
            continue;
        }
        attachments.push(ParsedAttachment {
            filename,
            mime,
            size: data.len() as i64,
            cid,
            data,
        });
    }
    ParsedMessage {
        body_text,
        attachments,
    }
}

/// 从完整的 RFC822 邮件头解析出元数据（用于 BODY.PEEK[HEADER] 增量头同步）。
pub fn parse_header_info(raw: &[u8], uid: u32) -> HeaderInfo {
    let parser = MessageParser::new();
    let msg = parser.parse_headers(raw);
    let Some(msg) = msg else {
        return HeaderInfo {
            uid,
            message_id: String::new(),
            subject: String::new(),
            from_addr: String::new(),
            to_addrs: String::new(),
            cc_addrs: String::new(),
            date_ts: 0,
            size: raw.len() as i64,
            snippet: String::new(),
            flags: String::new(),
            has_attachments: false,
            headers_json: "{}".into(),
        };
    };
    let subject = msg.subject().unwrap_or("").trim().to_string();
    let from_addr = address_list(msg.from());
    let to_addrs = address_list(msg.to());
    let cc_addrs = address_list(msg.cc());
    let message_id = msg
        .message_id()
        .unwrap_or("")
        .trim_matches('<')
        .trim_matches('>')
        .to_string();
    let date_ts = msg.date().map(|d| d.to_timestamp()).unwrap_or(0);
    let headers_json = serde_json::json!({
        "message_id": message_id,
        "in_reply_to": text_list(msg.in_reply_to()),
        "references": text_list(msg.references()),
        "date": msg.date().map(|d| d.to_rfc3339()).unwrap_or_default(),
    })
    .to_string();
    HeaderInfo {
        uid,
        message_id,
        subject,
        from_addr,
        to_addrs,
        cc_addrs,
        date_ts,
        size: raw.len() as i64,
        snippet: String::new(),
        flags: String::new(),
        has_attachments: false,
        headers_json,
    }
}

fn address_list(list: Option<mail_parser::AddressList<'_>>) -> String {
    let Some(list) = list else {
        return String::new();
    };
    list.iter()
        .flat_map(|addr| -> Vec<mail_parser::Mailbox<'_>> {
            match addr {
                mail_parser::Address::Mailbox(mb) => vec![mb],
                mail_parser::Address::Group(group) => group.mailboxes().collect(),
            }
        })
        .map(|mb| match (mb.name(), mb.address()) {
            (Some(name), Some(email)) if !name.is_empty() => format!("{name} <{email}>"),
            (_, Some(email)) => email.to_string(),
            (Some(name), None) => name.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn text_list(list: Option<mail_parser::TextList<'_>>) -> String {
    list.map(|l| l.iter().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// HTML-only 邮件降级为可读纯文本：不执行脚本、不渲染标签、不加载外链。
pub fn html_to_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut skip = 0usize;
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if skip > 0 {
            if bytes[i].is_ascii_alphabetic() {
                skip -= 1;
                i += 1;
                continue;
            }
            if bytes[i] == b'>' {
                skip = 0;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'<' {
            if html[i..]
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case("<script"))
                || html[i..]
                    .get(..7)
                    .is_some_and(|s| s.eq_ignore_ascii_case("<style"))
            {
                skip = 7;
                i += 1;
                continue;
            }
            let end = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            let tag = &html[i..end];
            let lower = tag.to_ascii_lowercase();
            if lower.starts_with("<br")
                || lower.starts_with("</p")
                || lower.starts_with("</div")
                || lower.starts_with("</tr")
                || lower.starts_with("</h")
                || lower.starts_with("</li")
            {
                out.push('\n');
            } else if lower.starts_with("</td") || lower.starts_with("</th") {
                out.push(' ');
            }
            i = end;
            continue;
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    let decoded = decode_entities(&out);
    let mut result = String::with_capacity(decoded.len());
    let mut blank = 0;
    for ch in decoded.chars() {
        if ch == '\n' {
            blank += 1;
            if blank <= 2 {
                result.push('\n');
            }
        } else {
            blank = 0;
            if ch == '\r' {
                continue;
            }
            result.push(ch);
        }
    }
    result.trim().chars().take(MAX_BODY_BYTES / 3).collect()
}

fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let Some(end) = rest.find(';') else {
            out.push('&');
            break;
        };
        let entity = &rest[..end];
        let replacement = match entity {
            "nbsp" => " ".to_string(),
            "amp" => "&".to_string(),
            "lt" => "<".to_string(),
            "gt" => ">".to_string(),
            "quot" => "\"".to_string(),
            "apos" => "'".to_string(),
            "hellip" => "…".to_string(),
            "mdash" => "—".to_string(),
            "ndash" => "–".to_string(),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format!("&{entity};"))
            }
            _ if entity.starts_with('#') => entity[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("&{entity};")),
            _ => format!("&{entity};"),
        };
        out.push_str(&replacement);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// 生成邮件摘要（纯文本，折叠空白）。
pub fn snippet(text: &str, max_chars: usize) -> String {
    let flat: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect();
    flat
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_text_from_multipart_and_ignores_html() {
        let raw = concat!(
            "From: Alice <alice@example.com>\r\n",
            "To: bob@example.com\r\n",
            "Subject: =?UTF-8?B?5rWL6K+V5Li76aKY?=\r\n",
            "Date: Tue, 30 Dec 2026 10:00:00 +0800\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"b1\"\r\n",
            "\r\n",
            "--b1\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "你好，这是纯文本正文。\r\n",
            "--b1\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<p>HTML: <b>不应显示</b></p>\r\n",
            "--b1--\r\n"
        );
        let parsed = parse_raw(raw.as_bytes());
        assert!(parsed.body_text.contains("你好，这是纯文本正文"));
        assert!(!parsed.body_text.contains("不应显示"));
        let info = parse_header_info(raw.as_bytes(), 42);
        assert_eq!(info.uid, 42);
        assert_eq!(info.subject, "测试主题");
        assert_eq!(info.from_addr, "Alice <alice@example.com>");
    }

    #[test]
    fn html_only_mail_degrades_to_plain_text_without_scripts_or_images() {
        let raw = concat!(
            "From: news@example.com\r\n",
            "Subject: HTML only\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><head><style>body{color:red}</style></head><body>",
            "<script>alert('xss')</script>",
            "<h1>季度报告</h1><p>第一行<br>第二行 &amp; <a href=\"https://example.com\">链接</a></p>",
            "<img src=\"https://tracker.example/pixel.gif\">",
            "</body></html>"
        );
        let parsed = parse_raw(raw.as_bytes());
        assert!(parsed.body_text.contains("季度报告"));
        assert!(parsed.body_text.contains("第一行\n第二行 & 链接"));
        assert!(!parsed.body_text.contains("alert"));
        assert!(!parsed.body_text.contains("<img"));
        assert!(!parsed.body_text.contains("tracker.example"));
    }

    #[test]
    fn decodes_gbk_plain_text_and_extracts_attachment() {
        let (gbk, _, _) = encoding_rs::GBK.encode("中文附件说明");
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"From: alice@example.com\r\nSubject: GBK\r\nMIME-Version: 1.0\r\n\
              Content-Type: multipart/mixed; boundary=\"m1\"\r\n\r\n\
              --m1\r\nContent-Type: text/plain; charset=gbk\r\nContent-Transfer-Encoding: base64\r\n\r\n",
        );
        raw.extend_from_slice(
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &gbk).as_bytes(),
        );
        raw.extend_from_slice(
            b"\r\n--m1\r\nContent-Type: application/pdf; name=\"report.pdf\"\r\n\
              Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
              Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--m1--\r\n",
        );
        let parsed = parse_raw(&raw);
        assert_eq!(parsed.body_text.trim(), "中文附件说明");
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].filename, "report.pdf");
        assert_eq!(parsed.attachments[0].mime, "application/pdf");
        assert_eq!(parsed.attachments[0].data, b"%PDF-1.4\n");
    }
}
