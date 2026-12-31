//! Only these transports can leave the process. Never surface upstream bodies,
//! error strings or request URLs: Telegram and Feishu use secrets in paths.
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{error::AppError, hub_common::bad};

use super::Config;

mod github_mcp;

pub(super) fn github_tools(config: Config) -> Result<Value, AppError> {
    github_mcp::fetch(config)
}

const FEISHU: &str = "https://open.feishu.cn/open-apis/bot/v2/hook/";
const SLACK: &str = "https://slack.com/api/chat.postMessage";
const USER: &str = "https://api.github.com/user";
const REPOS: &str = "https://api.github.com/user/repos?sort=updated&direction=desc&per_page=20";

fn token_chars(token: &str) -> bool {
    token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn webhook(url: &str) -> bool {
    url.strip_prefix(FEISHU).is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    })
}

impl Config {
    pub(super) fn validate(&self) -> Result<(), AppError> {
        match self {
            Config::Telegram { token, target } => {
                let valid = token.split_once(':').is_some_and(|(id, secret)| {
                    (1..=20).contains(&id.len())
                        && id.bytes().all(|c| c.is_ascii_digit())
                        && (20..=128).contains(&secret.len())
                        && token_chars(secret)
                });
                if !valid
                    || !target
                        .parse::<i64>()
                        .is_ok_and(|id| id != 0 && id.to_string() == *target)
                {
                    return Err(bad(
                        "invalid_telegram",
                        "请填写 Telegram Bot Token 和数字 Chat ID",
                    ));
                }
            }
            Config::Feishu { token } if !webhook(token) => {
                return Err(bad(
                    "invalid_feishu",
                    "请填写飞书自定义机器人官方 HTTPS Webhook 地址（不含查询参数）",
                ));
            }
            Config::Slack { token, target } => {
                if !token.starts_with("xoxb-")
                    || !(16..=512).contains(&token.len())
                    || !token_chars(token)
                    || !(8..=32).contains(&target.len())
                    || !target.starts_with(['C', 'G', 'D'])
                    || !target
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                {
                    return Err(bad(
                        "invalid_slack",
                        "请填写 Slack xoxb- 机器人令牌和频道 ID",
                    ));
                }
            }
            Config::Github { token }
                if !(20..=512).contains(&token.len())
                    || !token_chars(token)
                    || !(token.starts_with("github_pat_") || token.starts_with("ghp_")) =>
            {
                return Err(bad(
                    "invalid_github",
                    "请填写 GitHub 个人访问令牌（github_pat_ 或 ghp_）",
                ));
            }
            _ => {}
        }
        Ok(())
    }
}

fn failed() -> AppError {
    AppError::api(
        axum::http::StatusCode::BAD_GATEWAY,
        "channel_remote_error",
        "未收到有效的成功回执，请检查网络、凭据和授权范围。发送结果不确定时请核对目标端，避免重复发送。",
    )
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(8)))
            .build(),
    )
}

fn authorization(token: &str) -> Result<ureq::http::HeaderValue, AppError> {
    let mut value =
        ureq::http::HeaderValue::try_from(format!("Bearer {token}")).map_err(|_| failed())?;
    value.set_sensitive(true);
    Ok(value)
}

fn response(
    mut response: ureq::http::Response<ureq::Body>,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    if response.status().as_u16() != 200 {
        return Err(failed());
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|_| failed())
}

pub(super) fn notify(config: &Config, text: &str) -> Result<(), AppError> {
    config.validate()?;
    let agent = agent();
    let (request, body) = match config {
        Config::Telegram { token, target } => (
            agent.post(format!("https://api.telegram.org/bot{token}/sendMessage")),
            json!({"chat_id":target, "text":text, "link_preview_options":{"is_disabled":true}}),
        ),
        Config::Feishu { token } => (
            agent.post(token.as_str()),
            json!({"msg_type":"text", "content":{"text":text}}),
        ),
        Config::Slack { token, target } => (
            agent
                .post(SLACK)
                .header("Authorization", authorization(token)?),
            json!({"channel":target, "text":text, "mrkdwn":false, "parse":"none", "unfurl_links":false, "unfurl_media":false}),
        ),
        _ => return Err(super::unavailable()),
    };
    let reply = request
        .header("Content-Type", "application/json; charset=utf-8")
        .send(body.to_string().as_str())
        .map_err(|_| failed())?;
    let value: Value =
        serde_json::from_slice(&response(reply, 64 * 1024)?).map_err(|_| failed())?;
    if !accepted(config, &value) {
        return Err(failed());
    }
    Ok(())
}

fn accepted(config: &Config, reply: &Value) -> bool {
    match config {
        Config::Telegram { .. } => reply["ok"] == true && reply["result"]["message_id"].is_i64(),
        Config::Feishu { .. } => {
            reply["code"] == 0 && reply.get("StatusCode").is_none_or(|code| code == 0)
        }
        Config::Slack { target, .. } => {
            reply["ok"] == true
                && reply["channel"].as_str() == Some(target.as_str())
                && reply["ts"].is_string()
        }
        _ => false,
    }
}

pub(super) fn github(config: Config) -> Result<Value, AppError> {
    config.validate()?;
    let Config::Github { token } = config else {
        return Err(super::unavailable());
    };
    let agent = agent();
    let auth = authorization(&token)?;
    let get = |url: &'static str, limit| {
        let reply = agent
            .get(url)
            .header("Authorization", auth.clone())
            .header("User-Agent", "zaook")
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|_| failed())?;
        response(reply, limit)
    };
    summary(&get(USER, 64 * 1024)?, &get(REPOS, 512 * 1024)?, &token)
}

fn summary(user: &[u8], repos: &[u8], token: &str) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct User {
        login: String,
        public_repos: u64,
        followers: u64,
    }
    #[derive(Deserialize, serde::Serialize)]
    struct Repository {
        full_name: String,
        private: bool,
        stargazers_count: u64,
        forks_count: u64,
        archived: bool,
    }
    let user: User = serde_json::from_slice(user).map_err(|_| failed())?;
    let repos: Vec<Repository> = serde_json::from_slice(repos).map_err(|_| failed())?;
    let valid = |name: &str| {
        !name.is_empty()
            && name.len() <= 128
            && !name.contains(token)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    if !valid(&user.login)
        || repos.len() > 20
        || repos.iter().any(|repo| {
            repo.full_name.contains(token)
                || !repo
                    .full_name
                    .split_once('/')
                    .is_some_and(|(owner, name)| valid(owner) && valid(name))
        })
    {
        return Err(failed());
    }
    Ok(
        json!({"login":user.login,"public_repos":user.public_repos,"followers":user.followers,"repos":repos}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_cannot_change_the_host_path_or_query() {
        let id = "01234567-89ab-cdef-abcd-ef0123456789";
        assert!(webhook(&format!("{FEISHU}{id}")));
        for invalid in [
            format!("https://open.feishu.cn@invalid.example/open-apis/bot/v2/hook/{id}"),
            format!("{FEISHU}{id}?a"),
            format!("{FEISHU}{id}/.."),
            format!("{FEISHU}{}", id.replace('-', "/")),
        ] {
            assert!(!webhook(&invalid));
        }
        let token = "123456789:abcdefghijklmnopqrstuv";
        for suffix in ["/getUpdates", "?redirect", "\r\n", "%2f", "#"] {
            let cfg = Config::Telegram {
                token: format!("{token}{suffix}"),
                target: "-123".into(),
            };
            assert!(cfg.validate().is_err());
        }
    }

    #[test]
    fn transport_success_alone_does_not_mean_delivery() {
        let cfg = Config::Slack {
            token: String::new(),
            target: "C1234567".into(),
        };
        assert!(!accepted(
            &cfg,
            &json!({"ok":false,"error":"channel_not_found"})
        ));
        assert!(!accepted(
            &cfg,
            &json!({"ok":true,"channel":"C7654321","ts":"1"})
        ));
        assert!(accepted(
            &cfg,
            &json!({"ok":true,"channel":"C1234567","ts":"1"})
        ));
        let cfg = Config::Feishu {
            token: String::new(),
        };
        assert!(!accepted(&cfg, &json!({"code":19001})));
        assert!(!accepted(&cfg, &json!({"StatusCode":0,"code":19001})));
        assert!(accepted(&cfg, &json!({"code":0})));
    }

    #[test]
    fn github_omits_private_profile_fields_and_rejects_token_echo() {
        let user =
            br#"{"login":"octo","public_repos":1,"followers":3,"email":"hidden","bio":"secret"}"#;
        let repos = br#"[{"full_name":"octo/test","private":true,"stargazers_count":0,"forks_count":1,"archived":false,"description":"hidden"}]"#;
        let data = summary(user, repos, "secret").unwrap();
        assert_eq!(data["repos"][0]["full_name"], "octo/test");
        assert!(!data.to_string().contains("hidden") && !data.to_string().contains("secret"));
        assert!(summary(user, repos, "test").is_err());
    }
}
