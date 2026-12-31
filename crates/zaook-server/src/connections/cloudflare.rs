//! A user API token is checked only against Cloudflare's own API. Never retain
//! the provider response, zone names or account metadata.
use std::time::Duration;

use serde_json::Value;

const VERIFY: &str = "https://api.cloudflare.com/client/v4/user/tokens/verify";
const ZONES: &str = "https://api.cloudflare.com/client/v4/zones?per_page=1";
const ACTIVE: &str = "https://api.cloudflare.com/client/v4/zones?per_page=1&status=active";

pub(super) struct Check {
    pub status: &'static str,
    pub total: Option<i64>,
    pub active: Option<i64>,
}

impl Check {
    fn without_zones(status: &'static str) -> Self {
        Self {
            status,
            total: None,
            active: None,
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
    let get = |url: &'static str| -> Result<Value, &'static str> {
        let mut response = agent
            .get(url)
            .header("Authorization", auth.clone())
            .call()
            .map_err(|_| "error")?;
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
    let count = |url| get(url).ok().and_then(|v| zone_count(&v));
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
