//! OIDC authorization-code flow helpers (PKCE S256, state store, token exchange).

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{auth::random_hex, error::AppError};

const MAX_STATES: usize = 128;
const STATE_TTL: Duration = Duration::from_secs(600);
const ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

struct Pending {
    verifier: String,
    created: Instant,
}

fn store() -> &'static Mutex<HashMap<String, Pending>> {
    static STORE: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn urlenc(s: &str) -> String {
    utf8_percent_encode(s, ENCODE_SET).to_string()
}

/// 64 hex chars: valid PKCE verifier (unreserved chars, 43..128 length).
pub(crate) fn new_verifier() -> String {
    random_hex(32)
}

pub(crate) fn challenge_s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Create a new one-time state bound to a PKCE verifier. Returns (state, verifier).
pub(crate) fn new_state() -> (String, String) {
    let state = random_hex(24);
    let verifier = new_verifier();
    let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
    purge(&mut map);
    if map.len() >= MAX_STATES
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, p)| p.created)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(
        state.clone(),
        Pending {
            verifier: verifier.clone(),
            created: Instant::now(),
        },
    );
    (state, verifier)
}

fn purge(map: &mut HashMap<String, Pending>) {
    map.retain(|_, p| p.created.elapsed() < STATE_TTL);
}

/// Consume state (one-time). Returns verifier if valid and unexpired.
pub(crate) fn take_state(state: &str) -> Option<String> {
    let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
    let p = map.remove(state)?;
    (p.created.elapsed() < STATE_TTL).then_some(p.verifier)
}

fn bad(msg: &str) -> AppError {
    AppError::Validation(msg.to_string())
}

/// Accept https:// URLs, or http:// only for localhost / 127.0.0.1.
pub(crate) fn validate_url(url: &str) -> Result<(), AppError> {
    let url = url.trim();
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("invalid url"));
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return if rest.is_empty() || rest.starts_with('/') {
            Err(bad("invalid url host"))
        } else {
            Ok(())
        };
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
        let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
        if name == "localhost" || name == "127.0.0.1" {
            return Ok(());
        }
        return Err(bad("http url only allowed for localhost"));
    }
    Err(bad("url must start with https://"))
}

pub(crate) fn build_authorize_url(
    authorize_url: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &str,
    state: &str,
    verifier: &str,
) -> String {
    let sep = if authorize_url.contains('?') {
        '&'
    } else {
        '?'
    };
    format!(
        "{authorize_url}{sep}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        urlenc(client_id),
        urlenc(redirect_uri),
        urlenc(scopes),
        urlenc(state),
        challenge_s256(verifier),
    )
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .build(),
    )
}

/// Blocking: exchange the code, return claims (userinfo preferred, JWT payload fallback).
#[allow(clippy::too_many_arguments)]
pub(crate) fn exchange_code(
    token_url: &str,
    userinfo_url: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<Value, AppError> {
    validate_url(token_url)?;
    let mut form = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
        urlenc(code),
        urlenc(redirect_uri),
        urlenc(client_id),
        urlenc(verifier)
    );
    if !client_secret.is_empty() {
        form.push_str(&format!("&client_secret={}", urlenc(client_secret)));
    }
    let agent = agent();
    let mut resp = agent
        .post(token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .send(form)
        .map_err(|e| AppError::Internal(format!("oidc token request failed: {e}")))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| AppError::Internal(format!("oidc token read failed: {e}")))?;
    if !(200..300).contains(&status) {
        return Err(AppError::Internal(format!(
            "oidc token endpoint HTTP {status}"
        )));
    }
    let token: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("oidc token parse failed: {e}")))?;
    let access = token.get("access_token").and_then(Value::as_str);
    if !userinfo_url.trim().is_empty()
        && let Some(access) = access
    {
        validate_url(userinfo_url)?;
        let mut r = agent
            .get(userinfo_url)
            .header("Authorization", &format!("Bearer {access}"))
            .header("Accept", "application/json")
            .call()
            .map_err(|e| AppError::Internal(format!("oidc userinfo failed: {e}")))?;
        let s = r.status().as_u16();
        if (200..300).contains(&s) {
            let body = r
                .body_mut()
                .read_to_string()
                .map_err(|e| AppError::Internal(format!("oidc userinfo read failed: {e}")))?;
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                return Ok(v);
            }
        }
    }
    if let Some(id_token) = token.get("id_token").and_then(Value::as_str)
        && let Some(claims) = decode_jwt_payload(id_token)
    {
        return Ok(claims);
    }
    Err(AppError::Internal("oidc: no usable claims".into()))
}

/// Decode (without verifying) the payload of a JWT received directly from the token endpoint over TLS.
pub(crate) fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let _h = parts.next()?;
    let payload = parts.next()?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Reduce to [A-Za-z0-9._@-], max 64 chars; None if empty.
pub(crate) fn sanitize_username(raw: &str) -> Option<String> {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let s = s.trim_matches('_').to_string();
    (!s.is_empty()).then_some(s)
}

pub(crate) fn extract_username(claims: &Value, claim: &str) -> Option<String> {
    let claim = if claim.trim().is_empty() {
        "preferred_username"
    } else {
        claim.trim()
    };
    let v = claims.get(claim).and_then(Value::as_str)?;
    sanitize_username(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(
            challenge_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn state_is_one_time() {
        let (s, v) = new_state();
        assert_eq!(take_state(&s), Some(v));
        assert_eq!(take_state(&s), None);
        assert_eq!(take_state("nope"), None);
    }

    #[test]
    fn state_store_bounded() {
        for _ in 0..(MAX_STATES + 20) {
            new_state();
        }
        assert!(store().lock().unwrap().len() <= MAX_STATES);
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://idp.example.com/auth").is_ok());
        assert!(validate_url("http://localhost:8080/auth").is_ok());
        assert!(validate_url("http://127.0.0.1/auth").is_ok());
        assert!(validate_url("http://example.com/auth").is_err());
        assert!(validate_url("http://localhost.evil.com/").is_err());
        assert!(validate_url("ftp://x").is_err());
        assert!(validate_url("https://").is_err());
    }

    #[test]
    fn username_sanitize() {
        assert_eq!(sanitize_username(" Al ice/x ").as_deref(), Some("Al_ice_x"));
        assert_eq!(sanitize_username("a@b.c").as_deref(), Some("a@b.c"));
        assert_eq!(sanitize_username("///"), None);
    }

    #[test]
    fn jwt_payload() {
        let p = URL_SAFE_NO_PAD.encode(br#"{"preferred_username":"bob"}"#);
        let claims = decode_jwt_payload(&format!("aaa.{p}.sig")).unwrap();
        assert_eq!(
            extract_username(&claims, "preferred_username").as_deref(),
            Some("bob")
        );
    }

    #[test]
    fn authorize_url_contains_params() {
        let u = build_authorize_url(
            "https://i/a",
            "cid",
            "https://p/cb",
            "openid email",
            "st",
            "ver",
        );
        assert!(u.contains("code_challenge_method=S256"));
        assert!(u.contains("scope=openid%20email"));
        assert!(u.contains("state=st"));
    }
}
