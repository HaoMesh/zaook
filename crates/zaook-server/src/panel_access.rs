//! 面板入口是登录前的附加门禁；不替代会话、RBAC 或 CSRF。
//! 所有路由（含静态资源及 WebSocket 升级）使用同一个 TCP 来源判定。
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Instant,
};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::RwLock;

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    audit::write_audit,
    auth::{constant_time_eq, cookie_value, random_hex, sha256_hex},
    config::SecurityConfig,
    db::Db,
    error::AppError,
};

const KEY: &str = "security.panel_access";
const COOKIE: &str = "zaook_entry";
const MAX_NETWORKS: usize = 64;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    entry_hash: String,
    allowlist: Vec<IpNet>,
    // 不落库；重启或更换入口后需要再次通过入口访问。
    #[serde(skip)]
    ticket: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Client {
    ip: IpAddr,
    proxied: bool,
}

pub(crate) struct PanelAccess {
    trusted_proxies: Vec<IpAddr>,
    secure: bool,
    policy: RwLock<Policy>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    // 省略表示保留，空串表示关闭；不向页面回传已设置的路径。
    entry: Option<String>,
    allowlist: Vec<String>,
    confirm: bool,
}

#[derive(Serialize)]
pub(crate) struct View {
    client_ip: IpAddr,
    proxied: bool,
    entry_enabled: bool,
    allowlist: Vec<String>,
}

impl Policy {
    fn allows(&self, ip: IpAddr) -> bool {
        self.allowlist.is_empty() || self.allowlist.iter().any(|net| net.contains(&ip))
    }

    fn view(&self, client: Client) -> View {
        View {
            client_ip: client.ip,
            proxied: client.proxied,
            entry_enabled: !self.entry_hash.is_empty(),
            allowlist: self.allowlist.iter().map(ToString::to_string).collect(),
        }
    }

    fn updated(&self, change: Update, client: Client) -> Result<Self, AppError> {
        if !change.confirm {
            return Err(AppError::Validation(
                "请确认已保存新入口并核对当前来源 IP".into(),
            ));
        }
        let entry_hash = match change.entry {
            None => self.entry_hash.clone(),
            Some(path) if path.is_empty() => String::new(),
            Some(path) if valid_entry(&path) => sha256_hex(&path),
            _ => {
                return Err(AppError::Validation(
                    "入口须为 / 加 8–64 位字母、数字、下划线或连字符".into(),
                ));
            }
        };
        if change.allowlist.len() > MAX_NETWORKS {
            return Err(AppError::Validation("IP 白名单最多 64 项".into()));
        }
        let mut allowlist = Vec::with_capacity(change.allowlist.len());
        for raw in change.allowlist {
            let value = raw.trim();
            let net = value
                .parse::<IpAddr>()
                .map(|ip| IpNet::from(ip.to_canonical()))
                .or_else(|_| value.parse::<IpNet>())
                .map_err(|_| AppError::Validation("白名单只接受 IPv4、IPv6 或 CIDR".into()))?;
            if net.prefix_len() == 0
                || net.addr() != net.network()
                || net.addr() != net.addr().to_canonical()
            {
                return Err(AppError::Validation(
                    "请使用规范的网络地址，禁止 /0 和映射 IPv6 网段".into(),
                ));
            }
            if !allowlist.contains(&net) {
                allowlist.push(net);
            }
        }
        let ticket = if entry_hash.is_empty() {
            String::new()
        } else if entry_hash == self.entry_hash {
            self.ticket.clone()
        } else {
            random_hex(32)
        };
        let policy = Self {
            entry_hash,
            allowlist,
            ticket,
        };
        if !policy.allows(client.ip) {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "lockout_guard",
                "为防止误锁，白名单必须包含当前来源 IP；清空列表可取消限制",
            ));
        }
        Ok(policy)
    }

    async fn save(&self, db: &Db) -> Result<(), AppError> {
        let encoded = serde_json::to_string(self)
            .map_err(|_| AppError::Internal("面板访问策略编码失败".into()))?;
        db.set_setting(KEY, &encoded).await
    }

    fn cookie(&self, secure: bool) -> HeaderValue {
        let secure = if secure { "; Secure" } else { "" };
        let clear = if self.ticket.is_empty() {
            "; Max-Age=0"
        } else {
            ""
        };
        HeaderValue::from_str(&format!(
            "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax{secure}{clear}",
            self.ticket
        ))
        .expect("hex entry ticket")
    }
}

fn valid_entry(path: &str) -> bool {
    (9..=65).contains(&path.len())
        && path.starts_with('/')
        && path.as_bytes()[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl PanelAccess {
    pub(crate) async fn load(db: &Db, security: &SecurityConfig) -> Result<Self, AppError> {
        let invalid = || AppError::Config("面板访问配置损坏，请用 reset-access 恢复".into());
        let mut policy = match db.get_setting(KEY).await? {
            None => Policy::default(),
            Some(raw) => serde_json::from_str::<Policy>(&raw).map_err(|_| invalid())?,
        };
        if policy.allowlist.len() > MAX_NETWORKS
            || policy.allowlist.iter().any(|net| net.prefix_len() == 0)
        {
            return Err(invalid());
        }
        if !policy.entry_hash.is_empty() {
            if policy.entry_hash.len() != 64
                || !policy.entry_hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid());
            }
            policy.ticket = random_hex(32);
        }
        Ok(Self {
            trusted_proxies: security
                .trusted_proxies
                .iter()
                .map(IpAddr::to_canonical)
                .collect(),
            secure: security.secure_cookie,
            policy: RwLock::new(policy),
        })
    }

    fn client(&self, peer: IpAddr, headers: &HeaderMap) -> Option<Client> {
        let peer = peer.to_canonical();
        let proxied = self.trusted_proxies.contains(&peer);
        let ip = if proxied {
            // 反代必须覆盖该头。拒绝重复值及多跳列表，绝不回退到代理的 IP。
            let mut values = headers.get_all("x-real-ip").iter();
            let ip = values.next()?.to_str().ok()?.parse::<IpAddr>().ok()?;
            if values.next().is_some() {
                return None;
            }
            ip.to_canonical()
        } else {
            peer
        };
        Some(Client { ip, proxied })
    }
}

pub fn protect(router: Router, state: &AppState) -> Router {
    router.layer(middleware::from_fn_with_state(
        state.panel_access.clone(),
        guard,
    ))
}

fn gated(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    crate::common_headers(&mut response);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn guard(
    State(access): State<Arc<PanelAccess>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request,
    next: Next,
) -> Response {
    let health = request.uri().path() == "/api/v1/health"
        && matches!(*request.method(), Method::GET | Method::HEAD);
    let policy = access.policy.read().await;
    let client = match access.client(peer.ip(), request.headers()) {
        Some(client) if policy.allows(client.ip) => client,
        None if health && policy.allowlist.is_empty() => Client {
            ip: peer.ip(),
            proxied: false,
        },
        _ => return gated(StatusCode::FORBIDDEN),
    };
    if !health && !policy.entry_hash.is_empty() {
        let path = request.uri().path();
        if request.method() == Method::GET
            && valid_entry(path)
            && constant_time_eq(&policy.entry_hash, &sha256_hex(path))
        {
            let mut redirect = gated(Redirect::to("/"));
            redirect
                .headers_mut()
                .insert(header::SET_COOKIE, policy.cookie(access.secure));
            return redirect;
        }
        if !cookie_value(request.headers(), COOKIE)
            .is_some_and(|v| constant_time_eq(&policy.ticket, &v))
        {
            return gated(StatusCode::NOT_FOUND);
        }
    }
    drop(policy);
    // 让登录限流、审计和面板白名单使用同一来源，不信任请求自带的转发链。
    let headers = request.headers_mut();
    headers.remove("x-forwarded-for");
    headers.insert(
        "x-real-ip",
        HeaderValue::from_str(&client.ip.to_string()).expect("IP address"),
    );
    request.extensions_mut().insert(client);
    next.run(request).await
}

pub(crate) async fn get(
    access: FileAccess,
    Extension(client): Extension<Client>,
) -> Json<ApiResponse<View>> {
    Json(ApiResponse {
        data: access.state.panel_access.policy.read().await.view(client),
    })
}

pub(crate) async fn put(
    access: FileAccess,
    Extension(client): Extension<Client>,
    payload: Result<Json<Update>, JsonRejection>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    let panel = &access.state.panel_access;
    let mut detail = json!({});
    let result = async {
        let change = json_body(payload)?;
        detail = json!({"allowlist_count":change.allowlist.len(), "entry_changed":change.entry.is_some()});
        let mut policy = panel.policy.write().await;
        let updated = policy.updated(change, client)?;
        updated.save(&access.state.db).await?;
        *policy = updated;
        let mut response = Json(ApiResponse { data: policy.view(client) }).into_response();
        response.headers_mut().insert(header::SET_COOKIE, policy.cookie(panel.secure));
        Ok(response)
    }.await;
    access
        .audited("settings.access", KEY, detail, started, result)
        .await
}

pub async fn reset(db: &Db) -> Result<(), AppError> {
    Policy::default().save(db).await?;
    write_audit(
        db,
        "cli",
        "127.0.0.1",
        "settings.access.reset",
        KEY,
        "success",
        &json!({}),
        0,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restart_keeps_access_rules_but_not_tickets_and_reset_recovers() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let remote = Client {
            ip: "192.0.2.12".parse().unwrap(),
            proxied: false,
        };
        let change = Update {
            entry: Some("/private-path".into()),
            allowlist: vec!["192.0.2.12".into()],
            confirm: true,
        };
        let policy = Policy::default().updated(change, remote).unwrap();
        policy.save(&db).await.unwrap();
        let raw = db.get_setting(KEY).await.unwrap().unwrap();
        assert!(!raw.contains("private-path") && !raw.contains(&policy.ticket));
        let security = SecurityConfig {
            secure_cookie: true,
            ..SecurityConfig::default()
        };
        let panel = PanelAccess::load(&db, &security).await.unwrap();
        let restored = panel.policy.read().await;
        assert!(restored.allows(remote.ip));
        assert!(!restored.allows("192.0.2.13".parse().unwrap()));
        assert_eq!(restored.entry_hash, policy.entry_hash);
        assert!(!restored.ticket.is_empty() && restored.ticket != policy.ticket);
        assert!(
            restored
                .cookie(panel.secure)
                .to_str()
                .unwrap()
                .contains("; Secure")
        );
        db.set_setting(KEY, "bad").await.unwrap();
        assert!(PanelAccess::load(&db, &security).await.is_err());
        reset(&db).await.unwrap();
        let recovered = PanelAccess::load(&db, &security).await.unwrap();
        let reset = recovered.policy.read().await;
        assert!(reset.entry_hash.is_empty() && reset.allowlist.is_empty());
    }
}
