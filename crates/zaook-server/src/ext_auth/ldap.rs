//! Minimal pure-Rust LDAPv3 client (Simple Bind + Search) with BER encoding.

use std::{sync::Arc, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use crate::error::AppError;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MSG: usize = 1 << 20;

fn err(msg: impl Into<String>) -> AppError {
    AppError::Internal(format!("ldap: {}", msg.into()))
}

// ---------------------------------------------------------------------------
// BER helpers
// ---------------------------------------------------------------------------

pub(crate) fn enc_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        let mut v = vec![0x80 | (bytes.len() - skip) as u8];
        v.extend_from_slice(&bytes[skip..]);
        v
    }
}

pub(crate) fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend(enc_len(content.len()));
    v.extend_from_slice(content);
    v
}

pub(crate) fn enc_int_tag(tag: u8, n: i64) -> Vec<u8> {
    let bytes = n.to_be_bytes();
    let mut start = 0;
    while start < 7
        && ((bytes[start] == 0x00 && bytes[start + 1] & 0x80 == 0)
            || (bytes[start] == 0xff && bytes[start + 1] & 0x80 != 0))
    {
        start += 1;
    }
    tlv(tag, &bytes[start..])
}

pub(crate) fn enc_int(n: i64) -> Vec<u8> {
    enc_int_tag(0x02, n)
}

pub(crate) fn enc_octets(s: &[u8]) -> Vec<u8> {
    tlv(0x04, s)
}

/// Parse one TLV: (tag, content, rest).
pub(crate) fn parse_tlv(buf: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *buf.first()?;
    let l0 = *buf.get(1)?;
    let (len, hdr) = if l0 < 0x80 {
        (l0 as usize, 2)
    } else {
        let n = (l0 & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *buf.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if end > buf.len() {
        return None;
    }
    Some((tag, &buf[hdr..end], &buf[end..]))
}

pub(crate) fn dec_int(content: &[u8]) -> Option<i64> {
    if content.is_empty() || content.len() > 8 {
        return None;
    }
    let mut n: i64 = if content[0] & 0x80 != 0 { -1 } else { 0 };
    for b in content {
        n = (n << 8) | *b as i64;
    }
    Some(n)
}

// ---------------------------------------------------------------------------
// Filters (RFC 4515)
// ---------------------------------------------------------------------------

/// Escape a value for safe insertion into a filter (RFC 4515 §3).
pub(crate) fn escape_filter(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'\\' | b'*' | b'(' | b')' | 0 => out.push_str(&format!("\\{b:02x}")),
            _ => out.push(b as char),
        }
    }
    // Non-ASCII bytes were pushed as chars of the byte value; redo properly for UTF-8.
    if v.is_ascii() {
        out
    } else {
        let mut o = String::new();
        for c in v.chars() {
            match c {
                '\\' | '*' | '(' | ')' | '\0' => o.push_str(&format!("\\{:02x}", c as u8)),
                _ => o.push(c),
            }
        }
        o
    }
}

fn unescape_value(v: &str) -> Result<Vec<u8>, AppError> {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            let h = v
                .get(i + 1..i + 3)
                .ok_or_else(|| err("bad filter escape"))?;
            out.push(u8::from_str_radix(h, 16).map_err(|_| err("bad filter escape"))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// Encode a filter string like `(&(objectClass=person)(uid=bob))` to BER.
/// Supports and/or/not, equality and presence.
pub(crate) fn encode_filter(f: &str) -> Result<Vec<u8>, AppError> {
    let f = f.trim();
    let (out, rest) = parse_filter(f.as_bytes(), 0)?;
    if !rest.is_empty() {
        return Err(err("trailing filter data"));
    }
    Ok(out)
}

fn parse_filter(b: &[u8], depth: usize) -> Result<(Vec<u8>, &[u8]), AppError> {
    if depth > 16 {
        return Err(err("filter too deep"));
    }
    if b.first() != Some(&b'(') {
        return Err(err("filter must start with '('"));
    }
    let mut rest = &b[1..];
    let kind = *rest.first().ok_or_else(|| err("empty filter"))?;
    if matches!(kind, b'&' | b'|' | b'!') {
        rest = &rest[1..];
        let mut inner = Vec::new();
        let mut count = 0;
        while rest.first() == Some(&b'(') {
            let (enc, r) = parse_filter(rest, depth + 1)?;
            inner.extend(enc);
            rest = r;
            count += 1;
        }
        if rest.first() != Some(&b')') || count == 0 || (kind == b'!' && count != 1) {
            return Err(err("malformed composite filter"));
        }
        let tag = match kind {
            b'&' => 0xA0,
            b'|' => 0xA1,
            _ => 0xA2,
        };
        return Ok((tlv(tag, &inner), &rest[1..]));
    }
    let close = rest
        .iter()
        .position(|c| *c == b')')
        .ok_or_else(|| err("unterminated filter"))?;
    let item = std::str::from_utf8(&rest[..close]).map_err(|_| err("filter not utf-8"))?;
    let (attr, val) = item
        .split_once('=')
        .ok_or_else(|| err("filter needs '='"))?;
    if attr.is_empty() || attr.ends_with(['~', '<', '>', ':']) || attr.contains(['(', '\\']) {
        return Err(err("unsupported filter operator"));
    }
    let enc = if val == "*" {
        tlv(0x87, attr.as_bytes())
    } else if val.contains('*') {
        return Err(err("substring filters unsupported"));
    } else {
        let mut c = enc_octets(attr.as_bytes());
        c.extend(enc_octets(&unescape_value(val)?));
        tlv(0xA3, &c)
    };
    Ok((enc, &rest[close + 1..]))
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

pub(crate) fn encode_bind_request(msg_id: i64, dn: &str, password: &str) -> Vec<u8> {
    let mut op = enc_int(3);
    op.extend(enc_octets(dn.as_bytes()));
    op.extend(tlv(0x80, password.as_bytes()));
    let mut m = enc_int(msg_id);
    m.extend(tlv(0x60, &op));
    tlv(0x30, &m)
}

pub(crate) fn encode_search_request(
    msg_id: i64,
    base: &str,
    filter: &str,
    attrs: &[&str],
    size_limit: i64,
) -> Result<Vec<u8>, AppError> {
    let mut op = enc_octets(base.as_bytes());
    op.extend(enc_int_tag(0x0A, 2)); // wholeSubtree
    op.extend(enc_int_tag(0x0A, 0)); // neverDerefAliases
    op.extend(enc_int(size_limit));
    op.extend(enc_int(10));
    op.extend(tlv(0x01, &[0x00])); // typesOnly = false
    op.extend(encode_filter(filter)?);
    let a: Vec<u8> = attrs
        .iter()
        .flat_map(|a| enc_octets(a.as_bytes()))
        .collect();
    op.extend(tlv(0x30, &a));
    let mut m = enc_int(msg_id);
    m.extend(tlv(0x63, &op));
    Ok(tlv(0x30, &m))
}

#[derive(Debug, PartialEq)]
pub(crate) enum Response {
    /// BindResponse (0x61) or SearchResultDone (0x65): result code + diagnostic.
    Result {
        tag: u8,
        code: i64,
        diag: String,
    },
    Entry {
        dn: String,
    },
    Other(u8),
}

pub(crate) fn decode_message(msg: &[u8]) -> Option<(i64, Response)> {
    let (tag, body, _) = parse_tlv(msg)?;
    if tag != 0x30 {
        return None;
    }
    let (t, id, rest) = parse_tlv(body)?;
    if t != 0x02 {
        return None;
    }
    let id = dec_int(id)?;
    let (op, content, _) = parse_tlv(rest)?;
    let resp = match op {
        0x61 | 0x65 => {
            let (t1, code, r) = parse_tlv(content)?;
            if t1 != 0x0A {
                return None;
            }
            let (_, _, r) = parse_tlv(r)?; // matchedDN
            let (_, diag, _) = parse_tlv(r)?;
            Response::Result {
                tag: op,
                code: dec_int(code)?,
                diag: String::from_utf8_lossy(diag).into_owned(),
            }
        }
        0x64 => {
            let (_, dn, _) = parse_tlv(content)?;
            Response::Entry {
                dn: String::from_utf8_lossy(dn).into_owned(),
            }
        }
        other => Response::Other(other),
    };
    Some((id, resp))
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub(crate) struct Conn {
    io: Box<dyn Io>,
    next_id: i64,
}

pub(crate) fn parse_url(url: &str) -> Result<(bool, String, u16), AppError> {
    let url = url.trim();
    let (tls, rest) = if let Some(r) = url.strip_prefix("ldaps://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ldap://") {
        (false, r)
    } else {
        return Err(AppError::Validation(
            "ldap url must start with ldap:// or ldaps://".into(),
        ));
    };
    let hostport = rest.split('/').next().unwrap_or("");
    if hostport.is_empty() {
        return Err(AppError::Validation("ldap url missing host".into()));
    }
    let default = if tls { 636 } else { 389 };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (
            h.trim_matches(['[', ']']).to_string(),
            p.parse::<u16>()
                .map_err(|_| AppError::Validation("invalid ldap port".into()))?,
        ),
        _ => (hostport.to_string(), default),
    };
    if host.is_empty() {
        return Err(AppError::Validation("ldap url missing host".into()));
    }
    Ok((tls, host, port))
}

impl Conn {
    pub(crate) async fn connect(url: &str) -> Result<Self, AppError> {
        let (tls, host, port) = parse_url(url)?;
        let tcp = timeout(IO_TIMEOUT, TcpStream::connect((host.as_str(), port)))
            .await
            .map_err(|_| err("connect timeout"))?
            .map_err(|e| err(format!("connect failed: {e}")))?;
        let io: Box<dyn Io> = if tls {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)]
            let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| err(format!("tls config: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = rustls::pki_types::ServerName::try_from(host.clone())
                .map_err(|_| err("invalid tls server name"))?;
            let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
            let stream = timeout(IO_TIMEOUT, connector.connect(name, tcp))
                .await
                .map_err(|_| err("tls handshake timeout"))?
                .map_err(|e| err(format!("tls handshake failed: {e}")))?;
            Box::new(stream)
        } else {
            Box::new(tcp)
        };
        Ok(Self { io, next_id: 1 })
    }

    async fn send(&mut self, data: &[u8]) -> Result<(), AppError> {
        timeout(IO_TIMEOUT, async {
            self.io.write_all(data).await?;
            self.io.flush().await
        })
        .await
        .map_err(|_| err("write timeout"))?
        .map_err(|e| err(format!("write failed: {e}")))
    }

    async fn read_message(&mut self) -> Result<Vec<u8>, AppError> {
        timeout(IO_TIMEOUT, async {
            let mut head = [0u8; 2];
            self.io.read_exact(&mut head).await?;
            let mut buf = head.to_vec();
            let len = if head[1] < 0x80 {
                head[1] as usize
            } else {
                let n = (head[1] & 0x7f) as usize;
                if n == 0 || n > 4 {
                    return Err(std::io::Error::other("bad length"));
                }
                let mut lb = vec![0u8; n];
                self.io.read_exact(&mut lb).await?;
                buf.extend_from_slice(&lb);
                lb.iter().fold(0usize, |a, b| (a << 8) | *b as usize)
            };
            if len > MAX_MSG {
                return Err(std::io::Error::other("message too large"));
            }
            let mut body = vec![0u8; len];
            self.io.read_exact(&mut body).await?;
            buf.extend(body);
            Ok(buf)
        })
        .await
        .map_err(|_| err("read timeout"))?
        .map_err(|e| err(format!("read failed: {e}")))
    }

    fn id(&mut self) -> i64 {
        let i = self.next_id;
        self.next_id += 1;
        i
    }

    /// Simple bind. Ok(true) on success, Ok(false) on invalidCredentials(49).
    pub(crate) async fn bind(&mut self, dn: &str, password: &str) -> Result<bool, AppError> {
        let id = self.id();
        self.send(&encode_bind_request(id, dn, password)).await?;
        loop {
            let raw = self.read_message().await?;
            match decode_message(&raw) {
                Some((
                    mid,
                    Response::Result {
                        tag: 0x61,
                        code,
                        diag,
                    },
                )) if mid == id => {
                    return match code {
                        0 => Ok(true),
                        49 | 48 => Ok(false),
                        c => Err(err(format!("bind failed code {c}: {diag}"))),
                    };
                }
                Some(_) => continue,
                None => return Err(err("malformed bind response")),
            }
        }
    }

    /// Search subtree; returns entry DNs.
    pub(crate) async fn search_dns(
        &mut self,
        base: &str,
        filter: &str,
        limit: i64,
    ) -> Result<Vec<String>, AppError> {
        let id = self.id();
        let req = encode_search_request(id, base, filter, &["1.1"], limit)?;
        self.send(&req).await?;
        let mut dns = Vec::new();
        loop {
            let raw = self.read_message().await?;
            match decode_message(&raw) {
                Some((mid, Response::Entry { dn })) if mid == id => dns.push(dn),
                Some((
                    mid,
                    Response::Result {
                        tag: 0x65,
                        code,
                        diag,
                    },
                )) if mid == id => {
                    // 4 = sizeLimitExceeded: still usable (we only need 1-2 entries).
                    return match code {
                        0 | 4 => Ok(dns),
                        c => Err(err(format!("search failed code {c}: {diag}"))),
                    };
                }
                Some(_) => continue,
                None => return Err(err("malformed search response")),
            }
        }
    }

    pub(crate) async fn unbind(mut self) {
        let id = self.id();
        let m = tlv(0x30, &[enc_int(id), tlv(0x42, &[])].concat());
        let _ = self.send(&m).await;
    }
}

pub(crate) struct LdapParams<'a> {
    pub url: &'a str,
    pub bind_dn: &'a str,
    pub bind_password: &'a str,
    pub base_dn: &'a str,
    pub user_filter: &'a str,
}

/// Verify credentials. Returns the user's DN on success, None on bad credentials / unknown user.
pub(crate) async fn authenticate(
    p: &LdapParams<'_>,
    username: &str,
    password: &str,
) -> Result<Option<String>, AppError> {
    if username.is_empty() || password.is_empty() {
        return Ok(None); // empty password would be an anonymous bind
    }
    let mut conn = Conn::connect(p.url).await?;
    if !p.bind_dn.is_empty() && !conn.bind(p.bind_dn, p.bind_password).await? {
        return Err(err("service account bind rejected"));
    }
    let filter = p
        .user_filter
        .replace("{username}", &escape_filter(username))
        .replace("%s", &escape_filter(username));
    let dns = conn.search_dns(p.base_dn, &filter, 2).await?;
    if dns.len() != 1 {
        conn.unbind().await;
        return Ok(None);
    }
    let dn = dns.into_iter().next().unwrap();
    conn.unbind().await;
    let mut user_conn = Conn::connect(p.url).await?;
    let ok = user_conn.bind(&dn, password).await?;
    user_conn.unbind().await;
    Ok(ok.then_some(dn))
}

/// Connectivity test: connect and (optionally) bind with the service account.
pub(crate) async fn test_connection(
    url: &str,
    bind_dn: &str,
    bind_password: &str,
) -> Result<String, AppError> {
    let mut conn = Conn::connect(url).await?;
    if bind_dn.is_empty() {
        conn.unbind().await;
        return Ok("connected (no bind DN configured)".into());
    }
    let ok = conn.bind(bind_dn, bind_password).await?;
    conn.unbind().await;
    if ok {
        Ok("bind successful".into())
    } else {
        Err(err("invalid credentials"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_encoding() {
        assert_eq!(enc_len(5), vec![5]);
        assert_eq!(enc_len(200), vec![0x81, 200]);
        assert_eq!(enc_len(300), vec![0x82, 1, 44]);
    }

    #[test]
    fn int_encoding() {
        assert_eq!(enc_int(3), vec![2, 1, 3]);
        assert_eq!(enc_int(128), vec![2, 2, 0, 0x80]);
        assert_eq!(enc_int(-1), vec![2, 1, 0xff]);
        assert_eq!(dec_int(&[0, 0x80]), Some(128));
        assert_eq!(dec_int(&[0xff]), Some(-1));
    }

    #[test]
    fn bind_request_bytes() {
        let m = encode_bind_request(1, "cn=a", "pw");
        assert_eq!(
            m,
            vec![
                0x30, 0x12, 0x02, 0x01, 0x01, 0x60, 0x0D, 0x02, 0x01, 0x03, 0x04, 0x04, b'c', b'n',
                b'=', b'a', 0x80, 0x02, b'p', b'w'
            ]
        );
    }

    #[test]
    fn decode_bind_response() {
        let body = [enc_int_tag(0x0A, 49), enc_octets(b""), enc_octets(b"bad")].concat();
        let msg = tlv(0x30, &[enc_int(1), tlv(0x61, &body)].concat());
        assert_eq!(
            decode_message(&msg),
            Some((
                1,
                Response::Result {
                    tag: 0x61,
                    code: 49,
                    diag: "bad".into()
                }
            ))
        );
    }

    #[test]
    fn decode_entry() {
        let body = [enc_octets(b"uid=bob,dc=x"), tlv(0x30, &[])].concat();
        let msg = tlv(0x30, &[enc_int(2), tlv(0x64, &body)].concat());
        assert_eq!(
            decode_message(&msg),
            Some((
                2,
                Response::Entry {
                    dn: "uid=bob,dc=x".into()
                }
            ))
        );
    }

    #[test]
    fn escape() {
        assert_eq!(escape_filter("a*(b)\\"), "a\\2a\\28b\\29\\5c");
        assert_eq!(escape_filter("bob"), "bob");
    }

    #[test]
    fn filter_encoding() {
        let f = encode_filter("(&(objectClass=person)(uid=bob))").unwrap();
        assert_eq!(f[0], 0xA0);
        assert!(encode_filter("(uid=*)").unwrap()[0] == 0x87);
        assert!(encode_filter("(uid=a*b)").is_err());
        assert!(encode_filter("uid=a").is_err());
        let inj = format!("(uid={})", escape_filter("*)(uid=*"));
        assert!(encode_filter(&inj).is_ok());
        let enc = encode_filter(&inj).unwrap();
        assert_eq!(enc[0], 0xA3);
    }

    #[test]
    fn url_parsing() {
        assert_eq!(parse_url("ldap://h").unwrap(), (false, "h".into(), 389));
        assert_eq!(
            parse_url("ldaps://h:1636/").unwrap(),
            (true, "h".into(), 1636)
        );
        assert!(parse_url("http://h").is_err());
    }

    #[test]
    fn tlv_truncated() {
        assert!(parse_tlv(&[0x30, 0x05, 1]).is_none());
    }
}
