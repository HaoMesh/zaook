//! A user API token is checked only against Cloudflare's own API. Never retain
//! the provider response, zone names or account metadata.
use std::time::Duration;

use serde_json::Value;

const VERIFY: &str = "https://api.cloudflare.com/client/v4/user/tokens/verify";
const ZONES: &str = "https://api.cloudflare.com/client/v4/zones?per_page=1";
const ACTIVE: &str = "https://api.cloudflare.com/client/v4/zones?per_page=1&status=active";

#[derive(Default)]
pub(super) struct Observation {
    pub expires_on: Option<String>,
    pub rate: Option<Rate>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Rate {
    pub remaining: i64,
    pub limit: i64,
    pub window: i64,
    pub resets_at: i64,
}

// https://developers.cloudflare.com/fundamentals/api/reference/limits/
// Pair a named policy with its own counter only. No inferred account limits.
fn rate(headers: &ureq::http::HeaderMap, now: i64) -> Option<Rate> {
    fn item<'a>(raw: &'a str, a: &str, b: &str) -> Option<(&'a str, i64, i64)> {
        let mut fields = raw.split(';').map(str::trim);
        let name = fields.next()?.strip_prefix('"')?.strip_suffix('"')?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"-_.".contains(&ch))
        {
            return None;
        }
        let (mut x, mut y) = (None, None);
        for field in fields {
            let (key, value) = field.split_once('=')?;
            let n = value.parse::<u32>().ok().map(i64::from)?;
            if key == a && x.is_none() {
                x = Some(n);
            } else if key == b && y.is_none() {
                y = Some(n);
            } else {
                return None;
            }
        }
        Some((name, x?, y?))
    }
    let limits = headers.get("ratelimit")?.to_str().ok()?;
    let policies = headers.get("ratelimit-policy")?.to_str().ok()?;
    for raw in limits.split(',') {
        let Some((name, remaining, reset)) = item(raw, "r", "t") else {
            continue;
        };
        for policy in policies.split(',') {
            let Some((key, limit, window)) = item(policy, "q", "w") else {
                continue;
            };
            if name == key && limit > 0 && remaining <= limit && reset > 0 && reset <= window {
                return Some(Rate {
                    remaining,
                    limit,
                    window,
                    resets_at: now.checked_add(reset)?,
                });
            }
        }
    }
    None
}

pub(super) struct Check {
    pub status: &'static str,
    pub total: Option<i64>,
    pub active: Option<i64>,
    pub observation: Observation,
}

impl Check {
    fn without_zones(status: &'static str) -> Self {
        Self {
            status,
            total: None,
            active: None,
            observation: Observation::default(),
        }
    }
}

pub(super) fn verify(token: &str) -> Check {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build(),
    );
    let Ok(mut auth) = ureq::http::HeaderValue::try_from(format!("Bearer {token}")) else {
        return Check::without_zones("error");
    };
    auth.set_sensitive(true);
    let mut observation = Observation::default();
    let mut get = |url: &'static str| -> Result<Value, &'static str> {
        let mut response = agent
            .get(url)
            .header("Authorization", auth.clone())
            .call()
            .map_err(|_| "error")?;
        if let Some(snapshot) = rate(response.headers(), crate::hub_common::now_unix()) {
            observation.rate = Some(snapshot);
        }
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err("invalid"),
            _ => return Err("error"),
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(128 * 1024)
            .read_to_vec()
            .map_err(|_| "error")?;
        serde_json::from_slice(&bytes).map_err(|_| "error")
    };
    let response = match get(VERIFY) {
        Ok(value) => value,
        Err(status) => return Check::without_zones(status),
    };
    if let Err(status) = token_status(&response) {
        return Check::without_zones(status);
    }
    // Count via pagination metadata, even for users with more than one page.
    observation.expires_on = response["result"]["expires_on"]
        .as_str()
        .filter(|s| s.len() <= 40 && s.as_bytes().get(10) == Some(&b'T'))
        .map(str::to_owned);
    let mut count = |url| get(url).ok().and_then(|v| zone_count(&v));
    let total = count(ZONES);
    let active = match total {
        Some(0) => Some(0),
        Some(n) => count(ACTIVE).filter(|a| *a <= n),
        None => None,
    };
    Check {
        status: if active.is_some() {
            "verified"
        } else {
            "limited"
        },
        total,
        active,
        observation,
    }
}

fn token_status(value: &Value) -> Result<(), &'static str> {
    match (
        value["success"].as_bool(),
        value["result"]["status"].as_str(),
    ) {
        (Some(true), Some("active")) => Ok(()),
        (Some(true), Some("disabled" | "expired")) => Err("invalid"),
        _ => Err("error"),
    }
}

fn zone_count(value: &Value) -> Option<i64> {
    if value["success"] != true || !value["result"].is_array() {
        return None;
    }
    value["result_info"]["total_count"]
        .as_i64()
        .filter(|n| *n >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counters_require_a_matching_valid_policy() {
        let mut headers = ureq::http::HeaderMap::new();
        headers.insert("ratelimit", "\"default\";r=11;t=20".parse().unwrap());
        headers.insert("ratelimit-policy", "\"burst\";q=100;w=60".parse().unwrap());
        assert_eq!(rate(&headers, 1000), None);
        headers.insert(
            "ratelimit-policy",
            "\"burst\";q=100;w=60, \"default\";w=300;q=1200"
                .parse()
                .unwrap(),
        );
        assert_eq!(
            rate(&headers, 1000),
            Some(Rate {
                remaining: 11,
                limit: 1200,
                window: 300,
                resets_at: 1020
            })
        );
        for raw in [
            "\"default\";r=1201;t=1",
            "\"default\";r=0;t=301",
            "\"default\";r=-1;t=12",
            "\"default\";r=1;t=1;r=2",
        ] {
            headers.insert("ratelimit", raw.parse().unwrap());
            assert_eq!(rate(&headers, 1000), None);
        }
    }

    #[test]
    fn malformed_or_failed_responses_cannot_report_active() {
        assert!(token_status(&json!({"success":false,"result":{"status":"active"}})).is_err());
        assert!(token_status(&json!({"success":true})).is_err());
        assert_eq!(
            token_status(&json!({"success":true,"result":{"status":"expired"}})),
            Err("invalid")
        );
        assert_eq!(zone_count(&json!({"success":true,"result":[]})), None);
        assert_eq!(
            zone_count(
                &json!({"success":true,"result":[{}],"result_info":{"count":1,"total_count":123}})
            ),
            Some(123)
        );
    }
}
