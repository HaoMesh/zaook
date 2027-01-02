use serde_json::Value;

use crate::{auth::now_unix, db::Db, error::AppError};

const REDACTED: &str = "***";

fn is_sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("password")
        || k.contains("token")
        || k.contains("secret")
        || k.contains("authorization")
        || k.contains("cookie")
        || k.contains("credential")
        || k.contains("passphrase")
        || k.contains("signature")
        || matches!(k.as_str(), "key" | "pass" | "apikey" | "privatekey" | "sshkey")
        || k.ends_with("_key")
        || k.ends_with("-key")
        || k.ends_with("_pass")
        || k.ends_with("-pass")
}

/// Recursively replace sensitive fields with `***` before audit persistence.
pub fn sanitize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String(REDACTED.to_owned()));
                } else {
                    out.insert(k.clone(), sanitize_json(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_json).collect()),
        other => other.clone(),
    }
}

/// Sanitize an arbitrary detail payload and encode it for storage.
pub fn sanitize_detail(detail: &Value) -> String {
    let clean = sanitize_json(detail);
    serde_json::to_string(&clean).unwrap_or_else(|_| "{}".to_string())
}

/// Best-effort redaction for raw text details that are not JSON objects.
pub fn sanitize_text(input: &str) -> String {
    const HEADERS: &[&str] = &["authorization:", "cookie:", "x-api-key:", "x-csrf-token:"];
    const VALUES: &[&str] = &[
        "password=", "password:", "token=", "token:", "secret=", "secret:", "api_key=",
        "api-key=", "private_key=", "passphrase=", "bearer ",
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let found = rest.char_indices().find_map(|(index, _)| {
            let tail = &rest[index..];
            [(HEADERS, true), (VALUES, false)]
                .into_iter()
                .find_map(|(markers, header)| {
                    markers.iter().find_map(|marker| {
                        tail.get(..marker.len())
                            .filter(|prefix| prefix.eq_ignore_ascii_case(marker))
                            .map(|_| (index + marker.len(), header))
                    })
                })
        });
        let Some((after_marker, header)) = found else {
            out.push_str(rest);
            break;
        };
        let tail = rest[after_marker..].trim_start_matches([' ', '\t']);
        let value_start = rest.len() - tail.len();
        out.push_str(&rest[..value_start]);
        out.push_str(REDACTED);
        let end = if header {
            tail.find(['\r', '\n'])
        } else if let Some(quote @ ('\'' | '"')) = tail.chars().next() {
            let mut escaped = false;
            tail[1..].char_indices().find_map(|(index, ch)| {
                if matches!(ch, '\r' | '\n') {
                    return Some(index + 1);
                }
                let end = !escaped && ch == quote;
                escaped = !escaped && ch == '\\';
                end.then_some(index + 2)
            })
        } else {
            tail.find(['&', ';', ' ', '\t', '\r', '\n'])
        };
        rest = &tail[end.unwrap_or(tail.len())..];
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub async fn write_audit(
    db: &Db,
    actor: &str,
    ip: &str,
    action: &str,
    target: &str,
    result: &str,
    detail: &Value,
    duration_ms: i64,
) -> Result<i64, AppError> {
    db.insert_audit(
        actor.to_string(),
        ip.to_string(),
        action.to_string(),
        target.to_string(),
        result.to_string(),
        sanitize_detail(detail),
        duration_ms.max(0),
        now_unix(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_sensitive_fields() {
        let raw = json!({
            "username": "admin",
            "password": "plain",
            "nested": {
                "csrf_token": "abc",
                "api_key": "k",
                "ok": true
            },
            "list": [{ "Authorization": "Bearer x" }, { "name": "keep" }]
        });
        let clean = sanitize_json(&raw);
        assert_eq!(clean["username"], "admin");
        assert_eq!(clean["password"], "***");
        assert_eq!(clean["nested"]["csrf_token"], "***");
        assert_eq!(clean["nested"]["api_key"], "***");
        assert_eq!(clean["nested"]["ok"], true);
        assert_eq!(clean["list"][0]["Authorization"], "***");
        assert_eq!(clean["list"][1]["name"], "keep");
        let encoded = sanitize_detail(&raw);
        assert!(!encoded.contains("plain"));
        assert!(!encoded.contains("Bearer x"));
    }

    #[test]
    fn redacts_plain_text_secrets() {
        let text = "username=admin&password=hunter2 token=abc123; ok=1";
        let clean = sanitize_text(text);
        assert!(!clean.contains("hunter2"));
        assert!(!clean.contains("abc123"));
        assert!(clean.contains("username=admin"));
    }

    #[test]
    fn redacts_full_header_values_regardless_of_case() {
        let text = "authorization: Bearer a1\r\nCOOKIE: a=b1; c=d1\nx-api-key: e1\nPassword='with space'&ok=1";
        assert_eq!(
            sanitize_text(text),
            "authorization: ***\r\nCOOKIE: ***\nx-api-key: ***\nPassword=***&ok=1"
        );
    }

    #[test]
    fn redacts_credentials_passphrases_and_bearer_tokens() {
        let raw = json!({
            "credentials": {"api_token": "cf-token"},
            "passphrase": "ssh-pass",
            "nested": [{"signature": "sig"}, {"bind_password": "bind"}],
            "safe": "keep"
        });
        let clean = sanitize_json(&raw);
        assert_eq!(clean["credentials"], "***");
        assert_eq!(clean["passphrase"], "***");
        assert_eq!(clean["nested"][0]["signature"], "***");
        assert_eq!(clean["nested"][1]["bind_password"], "***");
        assert_eq!(clean["safe"], "keep");
        let text = sanitize_text("password: a1 token: b2 Bearer c3 ok=1");
        assert!(!text.contains("a1") && !text.contains("b2") && !text.contains("c3"));
        assert!(text.contains("ok=1"));
    }
}
