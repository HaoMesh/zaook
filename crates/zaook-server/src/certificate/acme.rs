//! 内置 ACME 客户端：账户注册、订单、HTTP-01 / DNS-01 校验与证书安装。
//! 所有网络与 OpenSSL 调用在阻塞线程执行，私钥与 DNS 凭据只以密文落库。
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{
    CertInfo, CertPaths, WebsitePaths, acme_store, blocking, invalid, material, valid_domain,
    valid_name,
};
use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    db::Db,
    error::AppError,
    secret::SecretStore,
};

const DEFAULT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
const MAX_ACME_BODY: usize = 1024 * 1024;
const MAX_ORDER_DAYS: i64 = 90;
const ACME_POLL_TIMEOUT: Duration = Duration::from_secs(120);

static ACME_LOCK: Mutex<()> = Mutex::const_new(());

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/certificates/acme/accounts",
            get(list_accounts).post(create_account),
        )
        .route(
            "/certificates/acme/accounts/{id}",
            put(update_account).delete(delete_account),
        )
        .route(
            "/certificates/acme/dns-accounts",
            get(list_dns_accounts).post(create_dns_account),
        )
        .route(
            "/certificates/acme/dns-accounts/{id}",
            put(update_dns_account).delete(delete_dns_account),
        )
        .route("/certificates/acme/issue", post(issue_acme))
        .route("/certificates/acme/orders", get(list_orders))
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;
type Payload<T> = Result<Json<T>, JsonRejection>;

fn body<T>(payload: Payload<T>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|_| invalid("bad_request", "请求内容格式错误"))
}

fn secret_store(state: &AppState) -> Result<SecretStore, AppError> {
    let dir = state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    SecretStore::open(dir)
}

fn path_str(path: &Path) -> Result<&str, AppError> {
    path.to_str()
        .ok_or_else(|| invalid("certificate_invalid_path", "证书路径无效"))
}

// ---------------------------------------------------------------------------
// 账户与 DNS 凭据 API
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AccountInput {
    name: String,
    #[serde(default)]
    directory_url: String,
    #[serde(default)]
    email: String,
}

#[derive(Deserialize)]
struct DnsAccountInput {
    name: String,
    provider: String,
    #[serde(default)]
    credentials: Value,
}

#[derive(Deserialize)]
struct DnsAccountUpdate {
    name: String,
    provider: String,
    #[serde(default)]
    credentials: Option<Value>,
}

fn validate_account(input: &AccountInput) -> Result<(String, String, String), AppError> {
    let name = input.name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(invalid(
            "acme_invalid_account",
            "账户名称需为 2-32 位小写字母、数字或连字符",
        ));
    }
    let directory_url = if input.directory_url.trim().is_empty() {
        DEFAULT_DIRECTORY.to_string()
    } else {
        input.directory_url.trim().to_string()
    };
    if directory_url.len() > 512
        || directory_url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || !(directory_url.starts_with("https://")
            || directory_url.starts_with("http://127.0.0.1")
            || directory_url.starts_with("http://localhost"))
    {
        return Err(invalid(
            "acme_invalid_directory",
            "ACME 目录地址须为 HTTPS URL（本地测试允许 127.0.0.1 / localhost）",
        ));
    }
    let email = input.email.trim().to_string();
    if email.len() > 254
        || (!email.is_empty()
            && (!email.contains('@') || email.chars().any(|c| c.is_whitespace() || c.is_control())))
    {
        return Err(invalid("acme_invalid_email", "邮箱格式不正确"));
    }
    Ok((name, directory_url, email))
}

fn validate_dns_input(provider: &str, credentials: &Value) -> Result<(String, String), AppError> {
    let provider = provider.trim().to_ascii_lowercase();
    let object = credentials
        .as_object()
        .ok_or_else(|| invalid("acme_invalid_dns_account", "DNS 凭据须为 JSON 对象"))?;
    match provider.as_str() {
        "cloudflare" => {
            let token = object
                .get("api_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty() && v.len() <= 2048)
                .ok_or_else(|| {
                    invalid("acme_invalid_dns_account", "Cloudflare 凭据需要 api_token")
                })?;
            let _ = token;
            if let Some(zone) = object.get("zone_id").and_then(Value::as_str)
                && (zone.len() > 64 || zone.chars().any(|c| c.is_whitespace()))
            {
                return Err(invalid("acme_invalid_dns_account", "zone_id 格式不正确"));
            }
        }
        "webhook" => {
            let url = object
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| v.starts_with("https://") || v.starts_with("http://"))
                .ok_or_else(|| {
                    invalid("acme_invalid_dns_account", "Webhook 凭据需要 http(s) url")
                })?;
            if url.len() > 512 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(invalid("acme_invalid_dns_account", "Webhook 地址无效"));
            }
        }
        _ => {
            return Err(invalid(
                "acme_invalid_dns_account",
                "不支持的 DNS 服务商，可选 cloudflare / webhook",
            ));
        }
    }
    let normalized = serde_json::to_string(credentials)
        .map_err(|_| invalid("acme_invalid_dns_account", "DNS 凭据格式错误"))?;
    Ok((provider, normalized))
}

async fn list_accounts(access: FileAccess) -> Reply<Vec<acme_store::AcmeAccountView>> {
    let data = acme_store::list_accounts(&access.state.db).await?;
    Ok(Json(ApiResponse { data }))
}

async fn create_account(
    access: FileAccess,
    payload: Payload<AccountInput>,
) -> Reply<acme_store::AcmeAccountView> {
    let started = Instant::now();
    let result = async {
        let input = body(payload)?;
        let (name, directory_url, email) = validate_account(&input)?;
        let paths = CertPaths::from_env();
        let key_pem = blocking(move || generate_account_key(&paths)).await?;
        let secrets = secret_store(&access.state)?;
        acme_store::insert_account(
            &access.state.db,
            &secrets,
            &name,
            &directory_url,
            &email,
            &key_pem,
        )
        .await
    }
    .await;
    let target = result
        .as_ref()
        .map(|a| a.id.to_string())
        .unwrap_or_default();
    let data = access
        .audited(
            "certificate.acme_account_create",
            &target,
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update_account(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Payload<AccountInput>,
) -> Reply<acme_store::AcmeAccountView> {
    let started = Instant::now();
    let result = async {
        let input = body(payload)?;
        let (name, directory_url, email) = validate_account(&input)?;
        acme_store::update_account(&access.state.db, id, &name, &directory_url, &email).await
    }
    .await;
    let data = access
        .audited(
            "certificate.acme_account_update",
            &id.to_string(),
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_account(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let started = Instant::now();
    let result = acme_store::delete_account(&access.state.db, id).await;
    access
        .audited(
            "certificate.acme_account_delete",
            &id.to_string(),
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"deleted": true}),
    }))
}

async fn list_dns_accounts(access: FileAccess) -> Reply<Vec<acme_store::DnsAccountView>> {
    let data = acme_store::list_dns_accounts(&access.state.db).await?;
    Ok(Json(ApiResponse { data }))
}

async fn create_dns_account(
    access: FileAccess,
    payload: Payload<DnsAccountInput>,
) -> Reply<acme_store::DnsAccountView> {
    let started = Instant::now();
    let result = async {
        let input = body(payload)?;
        let name = input.name.trim().to_ascii_lowercase();
        if !valid_name(&name) {
            return Err(invalid(
                "acme_invalid_dns_account",
                "DNS 账户名称需为 2-32 位小写字母、数字或连字符",
            ));
        }
        let (provider, credentials) = validate_dns_input(&input.provider, &input.credentials)?;
        let secrets = secret_store(&access.state)?;
        acme_store::insert_dns_account(&access.state.db, &secrets, &name, &provider, &credentials)
            .await
    }
    .await;
    let target = result
        .as_ref()
        .map(|a| a.id.to_string())
        .unwrap_or_default();
    let data = access
        .audited(
            "certificate.dns_account_create",
            &target,
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update_dns_account(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Payload<DnsAccountUpdate>,
) -> Reply<acme_store::DnsAccountView> {
    let started = Instant::now();
    let result = async {
        let input = body(payload)?;
        let name = input.name.trim().to_ascii_lowercase();
        if !valid_name(&name) {
            return Err(invalid(
                "acme_invalid_dns_account",
                "DNS 账户名称需为 2-32 位小写字母、数字或连字符",
            ));
        }
        let (provider, credentials) = match &input.credentials {
            Some(value) => {
                let (provider, credentials) = validate_dns_input(&input.provider, value)?;
                (provider, Some(credentials))
            }
            None => {
                let provider = input.provider.trim().to_ascii_lowercase();
                if !matches!(provider.as_str(), "cloudflare" | "webhook") {
                    return Err(invalid("acme_invalid_dns_account", "不支持的 DNS 服务商"));
                }
                (provider, None)
            }
        };
        let secrets = secret_store(&access.state)?;
        acme_store::update_dns_account(
            &access.state.db,
            &secrets,
            id,
            &name,
            &provider,
            credentials.as_deref(),
        )
        .await
    }
    .await;
    let data = access
        .audited(
            "certificate.dns_account_update",
            &id.to_string(),
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_dns_account(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let started = Instant::now();
    let result = acme_store::delete_dns_account(&access.state.db, id).await;
    access
        .audited(
            "certificate.dns_account_delete",
            &id.to_string(),
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"deleted": true}),
    }))
}

#[derive(Deserialize)]
struct OrdersQuery {
    #[serde(default = "default_order_limit")]
    limit: usize,
}

fn default_order_limit() -> usize {
    50
}

async fn list_orders(
    access: FileAccess,
    Query(query): Query<OrdersQuery>,
) -> Reply<Vec<acme_store::AcmeOrderView>> {
    let data = acme_store::list_orders(&access.state.db, query.limit).await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// 申请与续签
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct IssueRequest {
    name: String,
    #[serde(default)]
    primary_domain: String,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    san_domains: Vec<String>,
    account_id: i64,
    challenge: String,
    #[serde(default)]
    dns_account_id: Option<i64>,
}

#[derive(Clone)]
struct AcmeJob {
    name: String,
    domains: Vec<String>,
    challenge: String,
    account_id: i64,
    dns_account_id: Option<i64>,
}

fn validate_issue_request(input: IssueRequest) -> Result<AcmeJob, AppError> {
    let name = input.name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(invalid(
            "certificate_invalid_name",
            "证书名称需为 2-32 位小写字母、数字或连字符",
        ));
    }
    let mut domains = Vec::new();
    for raw in std::iter::once(&input.primary_domain)
        .chain(&input.domains)
        .chain(&input.san_domains)
    {
        let domain = raw.trim().to_ascii_lowercase();
        if domain.is_empty() {
            continue;
        }
        if !valid_domain(&domain) || domain.parse::<std::net::IpAddr>().is_ok() {
            return Err(invalid(
                "certificate_invalid_domain",
                format!("域名不合法（仅支持 DNS 域名）：{}", sanitize_text(raw)),
            ));
        }
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    if domains.is_empty() || domains.len() > 20 {
        return Err(invalid(
            "certificate_invalid_domains",
            "至少填写 1 个、最多 20 个域名",
        ));
    }
    let challenge = input.challenge.trim().to_ascii_lowercase();
    if !matches!(challenge.as_str(), "http-01" | "dns-01") {
        return Err(invalid(
            "acme_invalid_challenge",
            "校验方式可选 http-01 / dns-01",
        ));
    }
    if domains.iter().any(|d| d.starts_with("*.")) && challenge != "dns-01" {
        return Err(invalid(
            "acme_wildcard_requires_dns",
            "通配符证书必须使用 dns-01 校验",
        ));
    }
    if challenge == "dns-01" && input.dns_account_id.is_none() {
        return Err(invalid(
            "acme_dns_account_required",
            "dns-01 校验需要选择 DNS 账户",
        ));
    }
    Ok(AcmeJob {
        name,
        domains,
        challenge,
        account_id: input.account_id,
        dns_account_id: input.dns_account_id,
    })
}

async fn issue_acme(access: FileAccess, payload: Payload<IssueRequest>) -> Reply<CertInfo> {
    let started = Instant::now();
    let result = async {
        let job = validate_issue_request(body(payload)?)?;
        let db = &access.state.db;
        let secrets = secret_store(&access.state)?;
        let account = acme_store::get_account(db, job.account_id, &secrets).await?;
        let dns = match job.dns_account_id {
            Some(id) => Some(acme_store::get_dns_account(db, id, &secrets).await?),
            None => None,
        };
        let order_id = acme_store::insert_order(
            db,
            acme_store::NewOrder {
                certificate_id: None,
                account_id: job.account_id,
                dns_account_id: job.dns_account_id,
                name: &job.name,
                domains: &job.domains,
                challenge: &job.challenge,
                status: "processing",
                detail: "",
            },
        )
        .await?;
        let paths = CertPaths::from_env();
        let nginx = WebsitePaths::from_env();
        let job_run = job.clone();
        let outcome = blocking(move || perform_order(&paths, &nginx, account, dns, &job_run)).await;
        match outcome {
            Ok(done) => {
                let installed =
                    super::install(db, WebsitePaths::from_env(), done.prepared, None).await;
                match installed {
                    Ok(cert) => {
                        if let Some(url) = done.account_url {
                            let _ = acme_store::set_account_url(db, job.account_id, &url).await;
                        }
                        acme_store::update_order(
                            db,
                            order_id,
                            Some(cert.id),
                            "valid",
                            "证书已签发并安装",
                        )
                        .await?;
                        Ok(cert)
                    }
                    Err(err) => {
                        let _ = acme_store::update_order(
                            db,
                            order_id,
                            None,
                            "failed",
                            &sanitize_text(&err.public_message()),
                        )
                        .await;
                        Err(err)
                    }
                }
            }
            Err(err) => {
                let _ = acme_store::update_order(
                    db,
                    order_id,
                    None,
                    "failed",
                    &sanitize_text(&err.public_message()),
                )
                .await;
                Err(err)
            }
        }
    }
    .await;
    let target = result.as_ref().map(|c| c.name.clone()).unwrap_or_default();
    let data = access
        .audited(
            "certificate.acme_issue",
            &target,
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

pub(super) async fn renew_builtin(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    id: i64,
    order: acme_store::AcmeOrderView,
    secrets: &SecretStore,
) -> Result<CertInfo, AppError> {
    let job = AcmeJob {
        name: order.name.clone(),
        domains: order.domains.clone(),
        challenge: order.challenge.clone(),
        account_id: order.account_id,
        dns_account_id: order.dns_account_id,
    };
    let account = acme_store::get_account(db, job.account_id, secrets).await?;
    let dns = match job.dns_account_id {
        Some(id) => Some(acme_store::get_dns_account(db, id, secrets).await?),
        None => None,
    };
    let order_id = acme_store::insert_order(
        db,
        acme_store::NewOrder {
            certificate_id: Some(id),
            account_id: job.account_id,
            dns_account_id: job.dns_account_id,
            name: &job.name,
            domains: &job.domains,
            challenge: &job.challenge,
            status: "processing",
            detail: "",
        },
    )
    .await?;
    let job_run = job.clone();
    let paths_run = paths.clone();
    let nginx_run = nginx.clone();
    let outcome =
        blocking(move || perform_order(&paths_run, &nginx_run, account, dns, &job_run)).await;
    match outcome {
        Ok(done) => {
            if let Some(url) = done.account_url {
                let _ = acme_store::set_account_url(db, job.account_id, &url).await;
            }
            match super::install(db, nginx, done.prepared, Some(id)).await {
                Ok(cert) => {
                    acme_store::update_order(
                        db,
                        order_id,
                        Some(cert.id),
                        "valid",
                        "证书已续签并安装",
                    )
                    .await?;
                    Ok(cert)
                }
                Err(err) => {
                    let _ = acme_store::update_order(
                        db,
                        order_id,
                        None,
                        "failed",
                        &sanitize_text(&err.public_message()),
                    )
                    .await;
                    Err(err)
                }
            }
        }
        Err(err) => {
            let _ = acme_store::update_order(
                db,
                order_id,
                None,
                "failed",
                &sanitize_text(&err.public_message()),
            )
            .await;
            Err(err)
        }
    }
}

// ---------------------------------------------------------------------------
// ACME 协议与挑战
// ---------------------------------------------------------------------------

fn generate_account_key(paths: &CertPaths) -> Result<String, AppError> {
    let stage = material::Stage::new(paths)?;
    let key = stage.0.join("account.key");
    material::openssl(
        paths,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            path_str(&key)?,
        ],
        "生成 ACME 账户密钥失败",
    )?;
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    fs::read_to_string(&key).map_err(AppError::from)
}

fn account_jwk(paths: &CertPaths, key: &Path) -> Result<(Value, String), AppError> {
    let stage = material::Stage::new(paths)?;
    let der_path = stage.0.join("account.pub.der");
    material::openssl(
        paths,
        &[
            "ec",
            "-in",
            path_str(key)?,
            "-pubout",
            "-outform",
            "DER",
            "-out",
            path_str(&der_path)?,
        ],
        "读取 ACME 账户公钥失败",
    )?;
    let der = fs::read(&der_path)?;
    if der.len() < 65 || der[der.len() - 65] != 0x04 {
        return Err(invalid("acme_account_key", "ACME 账户公钥格式异常"));
    }
    let x = URL_SAFE_NO_PAD.encode(&der[der.len() - 64..der.len() - 32]);
    let y = URL_SAFE_NO_PAD.encode(&der[der.len() - 32..]);
    let jwk = json!({"crv": "P-256", "kty": "EC", "x": x, "y": y});
    let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    let digest = Sha256::digest(canonical.as_bytes());
    let thumbprint = URL_SAFE_NO_PAD.encode(digest);
    Ok((jwk, thumbprint))
}

fn parse_der_length(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let first = *bytes.get(*pos)?;
    *pos += 1;
    if first & 0x80 == 0 {
        return Some(usize::from(first));
    }
    let count = usize::from(first & 0x7f);
    if count == 0 || count > 4 {
        return None;
    }
    let mut len = 0usize;
    for _ in 0..count {
        len = (len << 8) | usize::from(*bytes.get(*pos)?);
        *pos += 1;
    }
    Some(len)
}

fn parse_ecdsa_der(der: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    if *der.get(pos)? != 0x30 {
        return None;
    }
    pos += 1;
    let _seq_len = parse_der_length(der, &mut pos)?;
    if *der.get(pos)? != 0x02 {
        return None;
    }
    pos += 1;
    let r_len = parse_der_length(der, &mut pos)?;
    let r = der.get(pos..pos + r_len)?;
    pos += r_len;
    if *der.get(pos)? != 0x02 {
        return None;
    }
    pos += 1;
    let s_len = parse_der_length(der, &mut pos)?;
    let s = der.get(pos..pos + s_len)?;
    let trim = |v: &[u8]| -> Option<[u8; 32]> {
        let v = v.strip_prefix(&[0]).unwrap_or(v);
        if v.len() > 32 {
            return None;
        }
        let mut out = [0u8; 32];
        out[32 - v.len()..].copy_from_slice(v);
        Some(out)
    };
    let mut raw = Vec::with_capacity(64);
    raw.extend_from_slice(&trim(r)?);
    raw.extend_from_slice(&trim(s)?);
    Some(raw)
}

fn sign_es256(paths: &CertPaths, key: &Path, input: &str) -> Result<String, AppError> {
    let stage = material::Stage::new(paths)?;
    let input_path = stage.0.join("signing-input");
    let sig_path = stage.0.join("signature.der");
    fs::write(&input_path, input.as_bytes())?;
    material::openssl(
        paths,
        &[
            "dgst",
            "-sha256",
            "-sign",
            path_str(key)?,
            "-out",
            path_str(&sig_path)?,
            path_str(&input_path)?,
        ],
        "ACME 请求签名失败",
    )?;
    let der = fs::read(&sig_path)?;
    let raw =
        parse_ecdsa_der(&der).ok_or_else(|| invalid("acme_signature", "ACME 签名格式异常"))?;
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

#[derive(Deserialize)]
struct Directory {
    #[serde(rename = "newNonce")]
    new_nonce: String,
    #[serde(rename = "newAccount")]
    new_account: String,
    #[serde(rename = "newOrder")]
    new_order: String,
}

#[derive(Deserialize, Clone)]
struct Challenge {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct Authorization {
    status: String,
    identifier: Identifier,
    #[serde(default)]
    challenges: Vec<Challenge>,
    #[serde(default)]
    wildcard: bool,
}

#[derive(Deserialize)]
struct Identifier {
    value: String,
}

#[derive(Deserialize)]
struct Order {
    status: String,
    #[serde(default)]
    finalize: String,
    #[serde(default)]
    authorizations: Vec<String>,
    #[serde(default)]
    certificate: Option<String>,
}

struct AcmeHttp {
    location: Option<String>,
    body: String,
}

struct AcmeClient {
    agent: ureq::Agent,
    paths: CertPaths,
    _stage: material::Stage,
    key_path: PathBuf,
    jwk: Value,
    thumbprint: String,
    directory: Directory,
    nonce: Option<String>,
    kid: Option<String>,
}

impl AcmeClient {
    fn new(
        paths: CertPaths,
        directory_url: &str,
        key_pem: &str,
        account_url: Option<String>,
    ) -> Result<Self, AppError> {
        if !key_pem.contains("PRIVATE KEY") {
            return Err(invalid("acme_account_key", "ACME 账户密钥无效"));
        }
        let stage = material::Stage::new(&paths)?;
        let key_path = stage.0.join("account.key");
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key_path)?
            .write_all(key_pem.as_bytes())?;
        let (jwk, thumbprint) = account_jwk(&paths, &key_path)?;
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .max_redirects(5)
                .http_status_as_error(false)
                .build(),
        );
        let directory = fetch_directory(&agent, directory_url)?;
        Ok(Self {
            agent,
            paths,
            _stage: stage,
            key_path,
            jwk,
            thumbprint,
            directory,
            nonce: None,
            kid: account_url.filter(|v| !v.is_empty()),
        })
    }

    fn ensure_nonce(&mut self) -> Result<(), AppError> {
        if self.nonce.is_some() {
            return Ok(());
        }
        let response = self
            .agent
            .head(&self.directory.new_nonce)
            .call()
            .map_err(network_error)?;
        let nonce = response
            .headers()
            .get("Replay-Nonce")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| invalid("acme_nonce", "ACME 服务未返回 Nonce"))?;
        self.nonce = Some(nonce);
        Ok(())
    }

    fn post_jws(
        &mut self,
        url: &str,
        payload: Option<&Value>,
        use_jwk: bool,
    ) -> Result<AcmeHttp, AppError> {
        self.ensure_nonce()?;
        let nonce = self.nonce.take().unwrap_or_default();
        let mut protected = json!({
            "alg": "ES256",
            "nonce": nonce,
            "url": url,
        });
        if use_jwk {
            protected["jwk"] = self.jwk.clone();
        } else {
            let kid = self
                .kid
                .clone()
                .ok_or_else(|| invalid("acme_account", "ACME 账户尚未注册"))?;
            protected["kid"] = json!(kid);
        }
        let protected_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&protected)
                .map_err(|_| invalid("acme_request", "构造 ACME 请求失败"))?,
        );
        let payload_b64 = match payload {
            Some(value) => URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(value)
                    .map_err(|_| invalid("acme_request", "构造 ACME 请求失败"))?,
            ),
            None => String::new(),
        };
        let signing_input = format!("{protected_b64}.{payload_b64}");
        let signature = sign_es256(&self.paths, &self.key_path, &signing_input)?;
        let body = json!({
            "protected": protected_b64,
            "payload": payload_b64,
            "signature": signature,
        });
        let mut response = self
            .agent
            .post(url)
            .header("Content-Type", "application/jose+json")
            .send(body.to_string())
            .map_err(network_error)?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("Location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if let Some(nonce) = response
            .headers()
            .get("Replay-Nonce")
            .and_then(|v| v.to_str().ok())
        {
            self.nonce = Some(nonce.to_owned());
        }
        let text = read_limited(&mut response)?;
        if status >= 400 {
            return Err(acme_error(status, &text));
        }
        Ok(AcmeHttp {
            location,
            body: text,
        })
    }

    fn register_account(&mut self, email: &str) -> Result<String, AppError> {
        let mut payload = json!({"termsOfServiceAgreed": true});
        if !email.is_empty() {
            payload["contact"] = json!([format!("mailto:{email}")]);
        }
        let url = self.directory.new_account.clone();
        let response = self.post_jws(&url, Some(&payload), true)?;
        let url = response
            .location
            .ok_or_else(|| invalid("acme_account", "ACME 服务未返回账户地址"))?;
        self.kid = Some(url.clone());
        Ok(url)
    }

    fn new_order(&mut self, domains: &[String]) -> Result<(String, Order), AppError> {
        let identifiers: Vec<Value> = domains
            .iter()
            .map(|domain| json!({"type": "dns", "value": domain}))
            .collect();
        let url = self.directory.new_order.clone();
        let response = self.post_jws(&url, Some(&json!({"identifiers": identifiers})), false)?;
        let url = response
            .location
            .ok_or_else(|| invalid("acme_order", "ACME 服务未返回订单地址"))?;
        let order: Order = serde_json::from_str(&response.body)
            .map_err(|_| invalid("acme_order", "ACME 订单响应格式错误"))?;
        Ok((url, order))
    }

    fn authorization(&mut self, url: &str) -> Result<Authorization, AppError> {
        let response = self.post_jws(url, None, false)?;
        serde_json::from_str(&response.body)
            .map_err(|_| invalid("acme_authorization", "ACME 授权响应格式错误"))
    }

    fn trigger_challenge(&mut self, url: &str) -> Result<(), AppError> {
        self.post_jws(url, Some(&json!({})), false)?;
        Ok(())
    }

    fn poll_authorization(&mut self, url: &str) -> Result<(), AppError> {
        let deadline = Instant::now() + ACME_POLL_TIMEOUT;
        loop {
            let authz = self.authorization(url)?;
            match authz.status.as_str() {
                "valid" => return Ok(()),
                "invalid" | "deactivated" | "expired" | "revoked" => {
                    return Err(invalid(
                        "acme_validation_failed",
                        format!("域名 {} 校验未通过", sanitize_text(&authz.identifier.value)),
                    ));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(invalid("acme_timeout", "等待 ACME 域名校验超时"));
            }
            thread::sleep(Duration::from_secs(2));
        }
    }

    fn poll_order(&mut self, url: &str) -> Result<Order, AppError> {
        let deadline = Instant::now() + ACME_POLL_TIMEOUT;
        loop {
            let response = self.post_jws(url, None, false)?;
            let order: Order = serde_json::from_str(&response.body)
                .map_err(|_| invalid("acme_order", "ACME 订单响应格式错误"))?;
            match order.status.as_str() {
                "valid" => return Ok(order),
                "invalid" => return Err(invalid("acme_order_failed", "ACME 订单状态为 invalid")),
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(invalid("acme_timeout", "等待 ACME 订单完成超时"));
            }
            thread::sleep(Duration::from_secs(2));
        }
    }

    fn download_certificate(&mut self, url: &str) -> Result<String, AppError> {
        let response = self.post_jws(url, None, false)?;
        if !response.body.contains("-----BEGIN CERTIFICATE-----") {
            return Err(invalid("acme_certificate", "ACME 未返回 PEM 证书"));
        }
        Ok(response.body)
    }
}

fn fetch_directory(agent: &ureq::Agent, url: &str) -> Result<Directory, AppError> {
    let mut response = agent.get(url).call().map_err(network_error)?;
    let status = response.status().as_u16();
    let text = read_limited(&mut response)?;
    if status >= 400 {
        return Err(acme_error(status, &text));
    }
    serde_json::from_str(&text).map_err(|_| invalid("acme_directory", "ACME 目录响应格式错误"))
}

fn read_limited(response: &mut ureq::http::Response<ureq::Body>) -> Result<String, AppError> {
    let mut out = String::new();
    response
        .body_mut()
        .with_config()
        .limit(MAX_ACME_BODY as u64)
        .reader()
        .read_to_string(&mut out)
        .map_err(|_| invalid("acme_response", "读取 ACME 响应失败"))?;
    Ok(out)
}

fn network_error(error: ureq::Error) -> AppError {
    AppError::api(
        StatusCode::BAD_GATEWAY,
        "acme_network",
        match error {
            ureq::Error::Timeout(_) => "ACME 请求超时",
            ureq::Error::HostNotFound => "无法解析 ACME 服务地址",
            _ => "ACME 服务连接失败",
        },
    )
}

fn acme_error(status: u16, body: &str) -> AppError {
    #[derive(Deserialize)]
    struct Problem {
        #[serde(default)]
        detail: String,
        #[serde(rename = "type", default)]
        kind: String,
    }
    let problem: Option<Problem> = serde_json::from_str(body).ok();
    let detail = problem
        .as_ref()
        .map(|p| p.detail.trim())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            problem
                .as_ref()
                .map(|p| p.kind.trim())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or("ACME 服务拒绝请求");
    let detail: String = detail.chars().take(240).collect();
    AppError::api(
        StatusCode::BAD_GATEWAY,
        "acme_failed",
        format!("ACME 请求失败（HTTP {status}）：{}", sanitize_text(&detail)),
    )
}

// ---------------------------------------------------------------------------
// HTTP-01 / DNS-01 挑战准备
// ---------------------------------------------------------------------------

fn acme_webroot() -> PathBuf {
    std::env::var_os("ZAOOK_ACME_WEBROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/www/zaook-acme"))
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

struct HttpChallengeGuard {
    nginx: WebsitePaths,
    conf: PathBuf,
    files: Vec<PathBuf>,
}

impl Drop for HttpChallengeGuard {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
        let _ = fs::remove_file(&self.conf);
        let _ = crate::website::test_and_reload(&self.nginx);
    }
}

fn prepare_http_challenge(
    nginx: &WebsitePaths,
    domains: &[String],
    challenges: &[(String, String)],
) -> Result<HttpChallengeGuard, AppError> {
    let webroot = acme_webroot();
    let dir = webroot.join(".well-known/acme-challenge");
    fs::create_dir_all(&dir)?;
    let mut files = Vec::new();
    for (token, key_auth) in challenges {
        if !valid_token(token) {
            return Err(invalid("acme_challenge", "ACME HTTP-01 token 非法"));
        }
        let file = dir.join(token);
        fs::write(&file, key_auth.as_bytes())?;
        files.push(file);
    }
    if !nginx.conf_dir.is_dir() {
        for file in &files {
            let _ = fs::remove_file(file);
        }
        return Err(invalid(
            "acme_nginx_unavailable",
            "未找到 Nginx 配置目录，无法完成 HTTP-01 校验",
        ));
    }
    let conf = nginx.conf_dir.join("00-zaook-acme.conf");
    let server_names = domains.join(" ");
    let webroot_str = path_str(&webroot)?;
    let content = format!(
        "# Managed by zaook ACME HTTP-01. Removed after validation.\nserver {{\n    listen 80;\n    listen [::]:80;\n    server_name {server_names};\n    location ^~ /.well-known/acme-challenge/ {{\n        root {webroot_str};\n        default_type text/plain;\n    }}\n}}\n"
    );
    fs::write(&conf, content)?;
    if let Err(err) = crate::website::test_and_reload(nginx) {
        let _ = fs::remove_file(&conf);
        for file in &files {
            let _ = fs::remove_file(file);
        }
        return Err(err);
    }
    Ok(HttpChallengeGuard {
        nginx: nginx.clone(),
        conf,
        files,
    })
}

#[derive(Default, Deserialize)]
struct CloudflareZone {
    id: String,
}

#[derive(Deserialize)]
struct CloudflareEnvelope<T> {
    success: bool,
    #[serde(default)]
    result: Option<T>,
    #[serde(default)]
    errors: Vec<CloudflareError>,
}

#[derive(Deserialize)]
struct CloudflareError {
    #[serde(default)]
    message: String,
}

struct DnsProvider {
    provider: String,
    credentials: Value,
    agent: ureq::Agent,
}

impl DnsProvider {
    fn new(provider: &str, credentials: &str) -> Result<Self, AppError> {
        let credentials: Value = serde_json::from_str(credentials)
            .map_err(|_| invalid("acme_dns_account", "DNS 凭据格式错误"))?;
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .max_redirects(0)
                .http_status_as_error(false)
                .build(),
        );
        Ok(Self {
            provider: provider.to_owned(),
            credentials,
            agent,
        })
    }

    fn create_txt(&self, domain: &str, value: &str) -> Result<String, AppError> {
        let domain = domain.trim_start_matches("*.");
        let name = format!("_acme-challenge.{domain}");
        match self.provider.as_str() {
            "cloudflare" => self.cloudflare_create(&name, value),
            "webhook" => self.webhook("create", &name, value, None),
            _ => Err(invalid("acme_dns_provider", "不支持的 DNS 服务商")),
        }
    }

    fn delete_txt(&self, domain: &str, handle: &str) {
        let domain = domain.trim_start_matches("*.");
        let name = format!("_acme-challenge.{domain}");
        let result = match self.provider.as_str() {
            "cloudflare" => self.cloudflare_delete(handle),
            "webhook" => self.webhook("delete", &name, "", Some(handle)).map(|_| ()),
            _ => Ok(()),
        };
        if let Err(err) = result {
            tracing::warn!(error = %err.public_message(), "failed to clean up ACME DNS record");
        }
    }

    fn cloudflare_token(&self) -> Result<&str, AppError> {
        self.credentials
            .get("api_token")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid("acme_dns_account", "缺少 Cloudflare api_token"))
    }

    fn cloudflare_zone(&self, domain: &str) -> Result<String, AppError> {
        if let Some(zone) = self.credentials.get("zone_id").and_then(Value::as_str)
            && !zone.trim().is_empty()
        {
            return Ok(zone.trim().to_owned());
        }
        let token = self.cloudflare_token()?;
        let labels: Vec<&str> = domain.split('.').collect();
        for start in 0..labels.len().saturating_sub(1) {
            let candidate = labels[start..].join(".");
            let url = format!(
                "https://api.cloudflare.com/client/v4/zones?name={}",
                percent_encoding::utf8_percent_encode(
                    &candidate,
                    percent_encoding::NON_ALPHANUMERIC
                )
            );
            let mut response = self
                .agent
                .get(&url)
                .header("Authorization", &format!("Bearer {token}"))
                .call()
                .map_err(network_error)?;
            let status = response.status().as_u16();
            let text = read_limited(&mut response)?;
            if status >= 400 {
                return Err(cloudflare_error(status, &text));
            }
            let envelope: CloudflareEnvelope<Vec<CloudflareZone>> = serde_json::from_str(&text)
                .map_err(|_| invalid("acme_dns_cloudflare", "Cloudflare 区域响应格式错误"))?;
            if !envelope.success {
                return Err(cloudflare_error(status, &text));
            }
            if let Some(zone) = envelope.result.and_then(|zones| zones.into_iter().next()) {
                return Ok(zone.id);
            }
        }
        Err(invalid(
            "acme_dns_cloudflare",
            "未找到对应的 Cloudflare 区域，请在凭据中填写 zone_id",
        ))
    }

    fn cloudflare_create(&self, name: &str, value: &str) -> Result<String, AppError> {
        let token = self.cloudflare_token()?;
        let zone = self.cloudflare_zone(name.trim_start_matches("_acme-challenge."))?;
        let url = format!("https://api.cloudflare.com/client/v4/zones/{zone}/dns_records");
        let payload = json!({"type": "TXT", "name": name, "content": value, "ttl": 120});
        let mut response = self
            .agent
            .post(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .send(payload.to_string())
            .map_err(network_error)?;
        let status = response.status().as_u16();
        let text = read_limited(&mut response)?;
        if status >= 400 {
            return Err(cloudflare_error(status, &text));
        }
        let envelope: CloudflareEnvelope<CloudflareZone> = serde_json::from_str(&text)
            .map_err(|_| invalid("acme_dns_cloudflare", "Cloudflare 记录响应格式错误"))?;
        if !envelope.success {
            return Err(cloudflare_error(status, &text));
        }
        let record = envelope
            .result
            .map(|r| r.id)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("acme_dns_cloudflare", "Cloudflare 未返回记录 ID"))?;
        Ok(format!("{zone}:{record}"))
    }

    fn cloudflare_delete(&self, handle: &str) -> Result<(), AppError> {
        let (zone, record) = handle
            .split_once(':')
            .ok_or_else(|| invalid("acme_dns_cloudflare", "DNS 记录句柄无效"))?;
        if zone.is_empty() || record.is_empty() {
            return Err(invalid("acme_dns_cloudflare", "DNS 记录句柄无效"));
        }
        let token = self.cloudflare_token()?;
        let url = format!("https://api.cloudflare.com/client/v4/zones/{zone}/dns_records/{record}");
        let mut response = self
            .agent
            .delete(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(network_error)?;
        let status = response.status().as_u16();
        let text = read_limited(&mut response)?;
        if status >= 400 {
            return Err(cloudflare_error(status, &text));
        }
        Ok(())
    }

    fn webhook(
        &self,
        action: &str,
        name: &str,
        value: &str,
        record_id: Option<&str>,
    ) -> Result<String, AppError> {
        let url = self
            .credentials
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("acme_dns_account", "缺少 Webhook 地址"))?;
        let payload = json!({
            "action": action,
            "name": name,
            "value": value,
            "record_id": record_id,
        });
        let mut request = self
            .agent
            .post(url)
            .header("Content-Type", "application/json");
        if let Some(token) = self
            .credentials
            .get("token")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        let mut response = request.send(payload.to_string()).map_err(network_error)?;
        let status = response.status().as_u16();
        let text = read_limited(&mut response)?;
        if status >= 400 {
            return Err(AppError::api(
                StatusCode::BAD_GATEWAY,
                "acme_dns_webhook",
                format!("DNS Webhook 返回 HTTP {status}"),
            ));
        }
        let record_id = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("record_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        Ok(record_id)
    }
}

fn cloudflare_error(status: u16, body: &str) -> AppError {
    let message = serde_json::from_str::<CloudflareEnvelope<Value>>(body)
        .ok()
        .and_then(|env| env.errors.into_iter().next().map(|e| e.message))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "Cloudflare API 请求失败".to_string());
    AppError::api(
        StatusCode::BAD_GATEWAY,
        "acme_dns_cloudflare",
        format!(
            "Cloudflare DNS 请求失败（HTTP {status}）：{}",
            sanitize_text(message.chars().take(160).collect::<String>().as_str())
        ),
    )
}

struct DnsCleanup {
    provider: DnsProvider,
    records: Vec<(String, String)>,
}

impl Drop for DnsCleanup {
    fn drop(&mut self) {
        for (domain, handle) in &self.records {
            self.provider.delete_txt(domain, handle);
        }
    }
}

fn dns_txt_value(key_auth: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(key_auth.as_bytes()))
}

struct PreparedOrder {
    prepared: material::Prepared,
    account_url: Option<String>,
}

fn perform_order(
    paths: &CertPaths,
    nginx: &WebsitePaths,
    account: acme_store::AcmeAccountRecord,
    dns: Option<acme_store::DnsAccountRecord>,
    job: &AcmeJob,
) -> Result<PreparedOrder, AppError> {
    let mut client = AcmeClient::new(
        paths.clone(),
        &account.view.directory_url,
        &account.key_pem,
        (!account.view.account_url.is_empty()).then(|| account.view.account_url.clone()),
    )?;
    let account_url = if client.kid.is_none() {
        Some(client.register_account(&account.view.email)?)
    } else {
        None
    };
    let (order_url, order) = client.new_order(&job.domains)?;
    if order.authorizations.is_empty() {
        return Err(invalid("acme_order", "ACME 订单缺少授权信息"));
    }

    let mut http_tokens = Vec::new();
    let mut dns_records = Vec::new();
    let mut dns_provider = None;
    let mut authz_urls = Vec::new();
    for authz_url in &order.authorizations {
        let authz = client.authorization(authz_url)?;
        if authz.status == "valid" {
            continue;
        }
        let challenge = authz
            .challenges
            .iter()
            .find(|c| c.kind == job.challenge)
            .ok_or_else(|| {
                invalid(
                    "acme_challenge",
                    format!("ACME 授权未提供 {} 校验方式", job.challenge),
                )
            })?;
        if !valid_token(&challenge.token) {
            return Err(invalid("acme_challenge", "ACME 挑战 token 非法"));
        }
        if challenge.status == "valid" {
            continue;
        }
        let key_auth = format!("{}.{}", challenge.token, client.thumbprint);
        let identifier = authz.identifier.value.trim_start_matches("*.").to_owned();
        let _ = authz.wildcard;
        if job.challenge == "http-01" {
            http_tokens.push((challenge.token.clone(), key_auth));
        } else {
            let record = dns
                .as_ref()
                .ok_or_else(|| invalid("acme_dns_account_required", "dns-01 校验需要 DNS 账户"))?;
            if dns_provider.is_none() {
                dns_provider = Some(DnsProvider::new(
                    &record.view.provider,
                    &record.credentials,
                )?);
            }
            let provider = dns_provider
                .as_ref()
                .ok_or_else(|| invalid("acme_dns_account", "DNS 服务商不可用"))?;
            let value = dns_txt_value(&key_auth);
            let handle = provider.create_txt(&identifier, &value)?;
            dns_records.push((identifier, handle));
        }
        authz_urls.push((authz_url.clone(), challenge.url.clone()));
    }

    let _http_guard = if job.challenge == "http-01" && !http_tokens.is_empty() {
        Some(prepare_http_challenge(nginx, &job.domains, &http_tokens)?)
    } else {
        None
    };
    let _dns_cleanup = dns_provider.map(|provider| DnsCleanup {
        provider,
        records: dns_records,
    });
    if job.challenge == "dns-01" && _dns_cleanup.is_some() {
        let wait = std::env::var("ZAOOK_ACME_DNS_WAIT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(5)
            .min(120);
        thread::sleep(Duration::from_secs(wait));
    }

    for (_, challenge_url) in &authz_urls {
        client.trigger_challenge(challenge_url)?;
    }
    for (authz_url, _) in &authz_urls {
        client.poll_authorization(authz_url)?;
    }
    drop(_http_guard);
    drop(_dns_cleanup);

    let stage = material::Stage::new(paths)?;
    let key_path = stage.0.join("key.pem");
    let csr_path = stage.0.join("request.csr");
    let csr_der_path = stage.0.join("request.der");
    let san = job
        .domains
        .iter()
        .map(|d| format!("DNS:{d}"))
        .collect::<Vec<_>>()
        .join(",");
    let subject = format!("/CN={}", job.domains[0]);
    let mut args = vec![
        "req".to_string(),
        "-new".to_string(),
        "-nodes".to_string(),
        "-newkey".to_string(),
        "ec".to_string(),
        "-pkeyopt".to_string(),
        "ec_paramgen_curve:prime256v1".to_string(),
        "-subj".to_string(),
        subject,
        "-addext".to_string(),
        format!("subjectAltName={san}"),
        "-keyout".to_string(),
        path_str(&key_path)?.to_string(),
        "-out".to_string(),
        path_str(&csr_path)?.to_string(),
    ];
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    material::openssl(paths, &arg_refs, "生成 ACME 证书请求失败")?;
    args.clear();
    material::openssl(
        paths,
        &[
            "req",
            "-in",
            path_str(&csr_path)?,
            "-outform",
            "DER",
            "-out",
            path_str(&csr_der_path)?,
        ],
        "转换 ACME 证书请求失败",
    )?;
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;
    let csr_der = fs::read(&csr_der_path)?;
    let finalize_payload = json!({"csr": URL_SAFE_NO_PAD.encode(csr_der)});
    client.post_jws(&order.finalize, Some(&finalize_payload), false)?;
    let done = client.poll_order(&order_url)?;
    let cert_url = done
        .certificate
        .ok_or_else(|| invalid("acme_certificate", "ACME 订单未返回证书地址"))?;
    let cert_pem = client.download_certificate(&cert_url)?;
    fs::write(stage.0.join("cert.pem"), cert_pem)?;
    let prepared = material::finish(paths, stage, &job.name, "acme")?;
    Ok(PreparedOrder {
        prepared,
        account_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certificate::acme_store;
    use crate::secret::SecretStore;

    #[test]
    fn parses_ecdsa_der_and_trims_leading_zeros() {
        let der = [0x30, 0x08, 0x02, 0x01, 0x01, 0x02, 0x03, 0x00, 0x80, 0x01];
        let raw = parse_ecdsa_der(&der).unwrap();
        assert_eq!(raw.len(), 64);
        assert_eq!(raw[31], 1);
        assert!(raw[32..63].iter().any(|b| *b != 0));
        assert_eq!(&raw[62..], &[0x80, 0x01]);
        assert!(parse_ecdsa_der(&[0x30, 0x00]).is_none());
    }

    #[test]
    fn dns_txt_value_is_sha256_base64url() {
        let value = dns_txt_value("token.thumbprint");
        assert_eq!(value.len(), 43);
        assert!(
            value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(value, dns_txt_value("other"));
    }

    #[test]
    fn validates_account_and_dns_inputs() {
        assert_eq!(
            validate_account(&AccountInput {
                name: " LetsEncrypt ".into(),
                directory_url: String::new(),
                email: "ops@example.com".into(),
            })
            .unwrap(),
            (
                "letsencrypt".into(),
                DEFAULT_DIRECTORY.into(),
                "ops@example.com".into()
            )
        );
        assert!(
            validate_account(&AccountInput {
                name: "x".into(),
                directory_url: String::new(),
                email: String::new(),
            })
            .is_err()
        );
        assert!(
            validate_account(&AccountInput {
                name: "le".into(),
                directory_url: "http://evil.example/dir".into(),
                email: String::new(),
            })
            .is_err()
        );
        assert!(validate_dns_input("cloudflare", &json!({})).is_err());
        assert!(validate_dns_input("cloudflare", &json!({"api_token": "tok"})).is_ok());
        assert!(validate_dns_input("webhook", &json!({"url": "https://example.com/hook"})).is_ok());
        assert!(
            validate_dns_input("unknown", &json!({"url": "https://example.com/hook"})).is_err()
        );
    }

    #[test]
    fn validates_issue_requests_and_wildcards() {
        let job = validate_issue_request(IssueRequest {
            name: "demo".into(),
            primary_domain: "demo.example.com".into(),
            domains: vec!["www.demo.example.com".into()],
            san_domains: Vec::new(),
            account_id: 1,
            challenge: "http-01".into(),
            dns_account_id: None,
        })
        .unwrap();
        assert_eq!(job.domains, ["demo.example.com", "www.demo.example.com"]);
        assert!(
            validate_issue_request(IssueRequest {
                name: "demo".into(),
                primary_domain: "*.example.com".into(),
                domains: Vec::new(),
                san_domains: Vec::new(),
                account_id: 1,
                challenge: "http-01".into(),
                dns_account_id: None,
            })
            .is_err()
        );
        assert!(
            validate_issue_request(IssueRequest {
                name: "demo".into(),
                primary_domain: "*.example.com".into(),
                domains: Vec::new(),
                san_domains: Vec::new(),
                account_id: 1,
                challenge: "dns-01".into(),
                dns_account_id: None,
            })
            .is_err()
        );
        assert!(
            validate_issue_request(IssueRequest {
                name: "demo".into(),
                primary_domain: "demo.example.com".into(),
                domains: Vec::new(),
                san_domains: Vec::new(),
                account_id: 1,
                challenge: "dns-01".into(),
                dns_account_id: Some(2),
            })
            .is_ok()
        );
    }

    #[tokio::test]
    async fn account_store_encrypts_secrets_and_rejects_duplicates() {
        let dir = std::env::temp_dir().join(format!("zaook-acme-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("panel.db")).unwrap();
        let secrets = SecretStore::from_hex(&hex::encode([7u8; 32])).unwrap();
        let created = acme_store::insert_account(
            &db,
            &secrets,
            "le",
            DEFAULT_DIRECTORY,
            "ops@example.com",
            "-----BEGIN PRIVATE KEY-----\nsecret-key\n-----END PRIVATE KEY-----",
        )
        .await
        .unwrap();
        assert_eq!(created.name, "le");
        let created_id = created.id;
        let raw: String = db
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT key_pem FROM ssl_acme_accounts WHERE id=?1",
                    [created_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw.contains("secret-key"));
        assert!(raw.starts_with("v1:"));
        let record = acme_store::get_account(&db, created.id, &secrets)
            .await
            .unwrap();
        assert!(record.key_pem.contains("secret-key"));
        assert!(
            acme_store::insert_account(&db, &secrets, "le", DEFAULT_DIRECTORY, "", "key")
                .await
                .is_err()
        );
        let list = acme_store::list_accounts(&db).await.unwrap();
        assert_eq!(list.len(), 1);
        let dns = acme_store::insert_dns_account(
            &db,
            &secrets,
            "cf",
            "cloudflare",
            r#"{"api_token":"cf-secret"}"#,
        )
        .await
        .unwrap();
        assert!(dns.has_credentials);
        let dns_id = dns.id;
        let raw: String = db
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT credentials FROM ssl_dns_accounts WHERE id=?1",
                    [dns_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(!raw.contains("cf-secret"));
        let dns_record = acme_store::get_dns_account(&db, dns.id, &secrets)
            .await
            .unwrap();
        assert!(dns_record.credentials.contains("cf-secret"));
        let order = acme_store::insert_order(
            &db,
            acme_store::NewOrder {
                certificate_id: None,
                account_id: created.id,
                dns_account_id: Some(dns.id),
                name: "demo",
                domains: &["demo.example.com".into()],
                challenge: "dns-01",
                status: "processing",
                detail: "",
            },
        )
        .await
        .unwrap();
        let orders = acme_store::list_orders(&db, 10).await.unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].id, order);
        assert_eq!(orders[0].domains, ["demo.example.com"]);
        assert!(
            acme_store::delete_account(&db, created.id).await.is_err(),
            "processing order must block account deletion"
        );
        acme_store::update_order(&db, order, None, "failed", "x")
            .await
            .unwrap();
        acme_store::delete_account(&db, created.id).await.unwrap();
        acme_store::delete_dns_account(&db, dns.id).await.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
