//! 证书库存、站点部署和续签。扫描不授予签发所有权，私钥不进入 SQLite 或响应。
mod acme;
mod acme_store;
mod material;
mod store;
#[cfg(test)]
mod tests;

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    db::Db,
    error::AppError,
    secret::SecretStore,
    website::{self, Website, WebsitePaths},
};
pub(crate) use material::PRIVATE_DIR;
pub use material::openssl_status;
use material::{Material, Prepared, Stage};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/certificates", get(list))
        .route("/certificates/upload", post(upload))
        .route("/certificates/self-signed", post(issue))
        .route("/certificates/{id}/renew", post(renew))
        .route("/certificates/{id}/auto-renew", put(auto_renew))
        .route("/certificates/{id}/bind", post(bind))
        .route("/certificates/{id}", axum::routing::delete(remove))
        .merge(acme::routes())
}

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn invalid(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::BAD_REQUEST, code, message)
}

// ---------------------------------------------------------------------------
// 路径配置
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CertPaths {
    pub dirs: Vec<PathBuf>,
    pub issue_dir: PathBuf,
    pub openssl_bin: PathBuf,
}

impl CertPaths {
    pub fn from_env() -> Self {
        let dirs = std::env::var("ZAOOK_CERT_DIRS")
            .ok()
            .map(|raw| {
                raw.split(':')
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .collect::<Vec<_>>()
            })
            .filter(|v: &Vec<PathBuf>| !v.is_empty())
            .unwrap_or_else(|| {
                vec![
                    PathBuf::from("/etc/letsencrypt/live"),
                    PathBuf::from("/etc/nginx/ssl"),
                    PathBuf::from("/etc/zaook/certs"),
                ]
            });
        let issue_dir = std::env::var_os("ZAOOK_CERT_ISSUE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/zaook/certs"));
        let openssl_bin = std::env::var_os("ZAOOK_OPENSSL_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("openssl"));
        Self {
            dirs,
            issue_dir,
            openssl_bin,
        }
    }
}

const DAY: i64 = 86400;

fn validity(end: i64, now: i64) -> (i64, String) {
    let left = end - now;
    let status = if left <= 0 {
        "expired"
    } else if left <= 30 * DAY {
        "expiring"
    } else {
        "ok"
    };
    (left.div_euclid(DAY), status.into())
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct CertInfo {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub subject: String,
    pub issuer: String,
    pub primary_domain: String,
    pub san_domains: Vec<String>,
    pub key_type: String,
    pub valid_from: i64,
    pub valid_to: i64,
    pub days_left: i64,
    pub status: String,
    pub source: String,
    pub auto_renew: bool,
    pub website_ids: Vec<i64>,
    pub managed: bool,
    pub discovered: bool,
    pub has_key: bool,
    pub created_at: i64,
    #[serde(skip)]
    key_path: String,
}

impl CertInfo {
    fn domains(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.primary_domain.as_str())
            .chain(self.san_domains.iter().map(String::as_str))
    }
    fn require_renewable(&self) -> Result<(), AppError> {
        if self.managed || self.source == "acme" {
            Ok(())
        } else {
            Err(invalid(
                "certificate_not_renewable",
                "外部证书请在原签发方续签，再更新文件或同名上传",
            ))
        }
    }
    fn due(&self, now: i64) -> bool {
        // 对短期证书仅在剩余三分之一有效期时续签，避免每次巡检都重签。
        self.auto_renew
            && self.valid_to - now <= (30 * DAY).min((self.valid_to - self.valid_from) / 3)
    }
    fn validate_site(&self, site: &Website) -> Result<(), AppError> {
        if !(self.valid_from..self.valid_to).contains(&now_unix()) {
            return Err(invalid("certificate_not_valid", "证书尚未生效或已经过期"));
        }
        if site.domains.is_empty()
            || !site.domains.iter().all(|domain| {
                self.domains().any(|pattern| {
                    domain.eq_ignore_ascii_case(pattern)
                        || pattern.strip_prefix("*.").is_some_and(|suffix| {
                            domain
                                .split_once('.')
                                .is_some_and(|(_, rest)| rest.eq_ignore_ascii_case(suffix))
                        })
                })
            })
        {
            return Err(invalid(
                "certificate_domain_mismatch",
                "证书须覆盖站点的所有域名",
            ));
        }
        if [&self.path, &self.key_path].iter().any(|p| {
            !p.starts_with('/')
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        }) {
            return Err(invalid(
                "certificate_invalid_path",
                "证书或私钥路径不适用于 Nginx",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct OpenSslStatus {
    pub available: bool,
    pub version: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CertList {
    pub openssl: OpenSslStatus,
    pub issue_dir: String,
    pub items: Vec<CertInfo>,
}

#[derive(Deserialize, Default)]
struct IssueInput {
    name: String,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    primary_domain: String,
    #[serde(default)]
    san_domains: Vec<String>,
    #[serde(default)]
    days: u32,
    #[serde(default, alias = "algorithm")]
    key_type: String,
}

#[derive(Deserialize)]
struct UploadInput {
    name: String,
    cert_pem: String,
    key_pem: String,
}

#[derive(Deserialize)]
struct BindInput {
    website_id: i64,
}
#[derive(Deserialize)]
struct AutoInput {
    #[serde(alias = "enabled")]
    auto_renew: bool,
}

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=32).contains(&bytes.len())
        && bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_domain(domain: &str) -> bool {
    if domain.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    let host = domain.strip_prefix("*.").unwrap_or(domain);
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn validate_issue(input: &IssueInput) -> Result<(String, Vec<String>, u32), AppError> {
    let name = input.name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(invalid(
            "certificate_invalid_name",
            "证书名称需为 2-32 位小写字母、数字或连字符",
        ));
    }
    let mut domains: Vec<String> = Vec::new();
    for raw in std::iter::once(&input.primary_domain)
        .chain(&input.domains)
        .chain(&input.san_domains)
    {
        let domain = raw.trim().to_ascii_lowercase();
        if domain.is_empty() {
            continue;
        }
        if !valid_domain(&domain) {
            return Err(invalid(
                "certificate_invalid_domain",
                format!("域名不合法：{}", sanitize_text(raw)),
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
    let days = if input.days == 0 { 365 } else { input.days };
    if !(1..=3650).contains(&days) {
        return Err(invalid(
            "certificate_invalid_days",
            "有效期需在 1-3650 天之间",
        ));
    }
    Ok((name, domains, days))
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| AppError::Internal(format!("certificate: {e}")))?
}

async fn discover(db: &Db, paths: CertPaths) -> Result<CertList, AppError> {
    let issue_dir = paths.issue_dir.to_string_lossy().into_owned();
    let (openssl, found) = blocking(move || {
        let status = openssl_status(&paths);
        let found = if status.available {
            material::scan(&paths)
        } else {
            Vec::new()
        };
        Ok((status, found))
    })
    .await?;
    store::sync(db, found).await?;
    Ok(CertList {
        openssl,
        issue_dir,
        items: store::list(db).await?,
    })
}

// 站点修改与证书替换共用锁，避免 nginx -t 看到另一操作尚未提交的配置。
// 慢速的密钥生成和 ACME 请求在获取站点锁及 SQLite 连接之前完成。
async fn install(
    db: &Db,
    nginx: WebsitePaths,
    prepared: Prepared,
    renewal: Option<i64>,
) -> Result<CertInfo, AppError> {
    let _guard = website::SITE_CHANGES.lock().await;
    db.with_conn(move |conn| {
        let Prepared {
            stage,
            material,
            dest,
        } = prepared;
        let c = &material.info;
        let tx = conn.unchecked_transaction()?;
        let existing = tx
            .query_row(
                "SELECT id,source FROM ssl_certificates WHERE cert_path=?1 AND discovered=0",
                [&c.path],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let replace = match (existing, renewal) {
            (None, None) => false,
            (Some((id, source)), Some(expected))
                if id == expected && matches!(source.as_str(), "selfsigned" | "acme") =>
            {
                true
            }
            (Some((_, source)), None) if source == "upload" && c.source == "upload" => true,
            _ => {
                return Err(invalid(
                    "certificate_name_conflict",
                    "证书名称冲突或原证书已变化，请刷新后重试",
                ));
            }
        };
        let reload = validate_bindings(&tx, c)?;
        let id = store::save(&tx, &material)?;
        let saved = store::get(&tx, id)?;
        stage.swap(&dest, replace)?;
        let apply = (|| {
            if reload {
                website::test_and_reload(&nginx)?;
            }
            tx.commit()?;
            Ok::<_, AppError>(())
        })();
        if let Err(err) = apply {
            if replace {
                stage.swap(&dest, true)?;
            } else {
                fs::rename(&dest, &stage.0)?;
            }
            if reload && matches!(err, AppError::Db(_)) {
                website::test_and_reload(&nginx)?;
            }
            return Err(err);
        }
        Ok(saved)
    })
    .await
}

fn validate_bindings(conn: &Connection, c: &CertInfo) -> Result<bool, AppError> {
    let mut stmt = conn.prepare("SELECT * FROM websites WHERE ssl_cert=?1")?;
    let mut reload = false;
    for site in stmt.query_map([&c.path], website::row_to_site)? {
        let site = site?;
        c.validate_site(&site)?;
        reload |= site.enabled;
    }
    Ok(reload)
}

async fn bind_site(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    id: i64,
    site_id: i64,
) -> Result<CertInfo, AppError> {
    let _guard = website::SITE_CHANGES.lock().await;
    let c = store::load(db, id).await?;
    let checked = blocking(move || material::recheck(&paths, &c)).await?;
    db.with_conn(move|conn|{
        let tx=conn.unchecked_transaction()?;
        let old=tx.query_row("SELECT * FROM websites WHERE id=?1",[site_id],website::row_to_site)
            .optional()?.ok_or_else(||AppError::api(StatusCode::NOT_FOUND,"website_not_found","站点不存在"))?;
        if !old.enabled {return Err(invalid("website_disabled","请先启用站点再绑定证书"));}
        let c=&checked.info;
        c.validate_site(&old)?;
        store::save(&tx,&checked)?;
        let mut site=old.clone();
        site.ssl_cert=c.path.clone();
        site.ssl_key=c.key_path.clone();
        if site.listen_port==80 {site.listen_port=443;}
        tx.execute("UPDATE websites SET ssl_cert=?1, ssl_key=?2, listen_port=?3, updated_at=?4 WHERE id=?5",
            params![site.ssl_cert,site.ssl_key,site.listen_port,now_unix(),site_id])?;
        let saved=store::get(&tx,id)?;
        website::apply_site(&nginx,&site)?;
        if let Err(e)=tx.commit() {
            website::apply_site(&nginx,&old)?;
            return Err(e.into());
        }
        Ok(saved)
    }).await
}

async fn delete_managed(db: &Db, paths: CertPaths, id: i64) -> Result<(), AppError> {
    let _guard = website::SITE_CHANGES.lock().await;
    db.with_conn(move |conn| {
        let tx = conn.unchecked_transaction()?;
        let c = store::get(&tx, id)?;
        let dest = material::destination(&paths, &c.name);
        let managed = !c.discovered && matches!(c.source.as_str(), "selfsigned" | "acme");
        if !managed
            || !valid_name(&c.name)
            || Path::new(&c.path) != dest.join("cert.pem")
            || Path::new(&c.key_path) != dest.join("key.pem")
        {
            return Err(AppError::forbidden(
                "certificate_not_managed",
                "仅允许删除面板签发的证书".into(),
            ));
        }
        let bound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM websites WHERE ssl_cert=?1 OR ssl_key=?2)",
            params![c.path, c.key_path],
            |r| r.get(0),
        )?;
        if bound {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "certificate_in_use",
                "请先在网站管理中解除绑定或更换证书",
            ));
        }
        tx.execute("DELETE FROM ssl_certificates WHERE id=?1", [id])?;
        let stage = Stage::new(&paths)?;
        fs::rename(&dest, &stage.0)?;
        if let Err(e) = tx.commit() {
            fs::rename(&stage.0, &dest)?;
            return Err(e.into());
        }
        Ok(())
    })
    .await
}

async fn set_auto(db: &Db, id: i64, enabled: bool) -> Result<CertInfo, AppError> {
    db.with_conn(move |conn| {
        let mut c = store::get(conn, id)?;
        if enabled {
            c.require_renewable()?;
        }
        conn.execute(
            "UPDATE ssl_certificates SET auto_renew=?1 WHERE id=?2",
            params![enabled, id],
        )?;
        c.auto_renew = enabled;
        Ok(c)
    })
    .await
}

/// 单次 SSL 续签的结果，供计划任务记录 stdout/stderr/退出码。
#[derive(Debug, Clone, Serialize)]
pub struct RenewOutput {
    pub ok: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn tool_available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

async fn run_renew_tool(program: &str, args: &[&str], timeout_secs: u64) -> RenewOutput {
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd.as_std_mut(), 0);
    cmd.args(args)
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RenewOutput {
                ok: false,
                exit_code: 127,
                stdout: String::new(),
                stderr: format!("无法启动 {program}：{e}"),
            };
        }
    };
    const MAX_STDOUT_CHARS: usize = 131_072;
    const MAX_STDERR_CHARS: usize = 32_768;
    #[cfg(unix)]
    let mut group = crate::ops::ChildProcessGroup::new(&child);
    let stdout = child.stdout.take().expect("piped renewal stdout");
    let stderr = child.stderr.take().expect("piped renewal stderr");
    let wait = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
        let (stdout, stderr) = tokio::try_join!(
            crate::ops::capture_log_text(stdout, MAX_STDOUT_CHARS),
            crate::ops::capture_log_text(stderr, MAX_STDERR_CHARS),
        )?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, stdout, stderr))
    }).await;
    match wait {
        Ok(Ok((status, mut stdout, mut stderr))) => {
            #[cfg(unix)]
            group.disarm();
            if let Some((end, _)) = stdout.char_indices().nth(MAX_STDOUT_CHARS) {
                stdout.truncate(end);
            }
            if let Some((end, _)) = stderr.char_indices().nth(MAX_STDERR_CHARS) {
                stderr.truncate(end);
            }
            RenewOutput { ok: status.success(), exit_code: status.code().unwrap_or(1), stdout, stderr }
        }
        Ok(Err(e)) => RenewOutput {
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("等待 {program} 结束失败：{e}"),
        },
        Err(_) => RenewOutput {
            ok: false,
            exit_code: 124,
            stdout: String::new(),
            stderr: format!("续签命令超时（{timeout_secs} 秒）"),
        },
    }
}
/// 没有可用客户端时返回 `ssl_renew_unavailable` 与明确原因。
async fn external_renew(target: &str, force: bool) -> Result<RenewOutput, AppError> {
    let target = target.trim();
    if target.starts_with('-')
        || target.len() > 253
        || !target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '*'))
        || target.contains("..")
    {
        return Err(invalid(
            "certificate_invalid_target",
            "续签目标仅支持字母、数字、点、连字符或通配符",
        ));
    }
    if tool_available("certbot") {
        let mut args: Vec<&str> = vec!["renew", "--non-interactive"];
        if !target.is_empty() {
            if target.contains('*') {
                return Err(invalid(
                    "certificate_invalid_target",
                    "certbot 仅支持按证书名称续签，请填写证书名称或留空续签全部",
                ));
            }
            args.push("--cert-name");
            args.push(target);
            if force {
                args.push("--force-renewal");
            }
        }
        return Ok(run_renew_tool("certbot", &args, 180).await);
    }
    let acme = std::env::var("ZAOOK_ACME_SH")
        .ok()
        .filter(|raw| Path::new(raw).is_file())
        .or_else(|| tool_available("acme.sh").then(|| "acme.sh".to_string()));
    if let Some(program) = acme {
        let args: Vec<&str> = if target.is_empty() {
            vec!["--renew-all"]
        } else if valid_domain(target) {
            if force {
                vec!["--renew", "-d", target, "--force"]
            } else {
                vec!["--renew", "-d", target]
            }
        } else {
            return Err(invalid(
                "certificate_invalid_target",
                "acme.sh 续签需填写合法域名或留空续签全部",
            ));
        };
        return Ok(run_renew_tool(&program, &args, 180).await);
    }
    Err(AppError::api(
        StatusCode::PRECONDITION_FAILED,
        "ssl_renew_unavailable",
        "未检测到 certbot / acme.sh，且目标不是面板自签证书；当前无法自动续签 SSL 证书。请先安装 ACME 客户端，或填写已由面板签发的自签证书名称。",
    ))
}

// 只允许一个签发流程创建根 CA，避免并发首次签发使用不同信任根。
static ISSUANCE: Mutex<()> = Mutex::const_new(());
static RENEWALS: Mutex<()> = Mutex::const_new(());

async fn sign(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    input: IssueInput,
    renewal: Option<i64>,
) -> Result<CertInfo, AppError> {
    let (name, domains, days) = validate_issue(&input)?;
    let _guard = ISSUANCE.lock().await;
    let prepared = blocking(move || {
        let key_type = if input.key_type.is_empty() {
            "RSA2048"
        } else {
            &input.key_type
        };
        material::issue(&paths, &name, &domains, days, key_type)
    })
    .await?;
    install(db, nginx, prepared, renewal).await
}

async fn renew_one(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    id: i64,
    automatic: bool,
) -> Result<CertInfo, AppError> {
    renew_one_with_secrets(db, paths, nginx, id, automatic, None).await
}

async fn renew_one_with_secrets(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    id: i64,
    automatic: bool,
    secrets: Option<&SecretStore>,
) -> Result<CertInfo, AppError> {
    let _guard = RENEWALS.lock().await;
    let c = store::load(db, id).await?;
    if automatic && !c.due(now_unix()) {
        return Ok(c);
    }
    c.require_renewable()?;
    let order = renewal_order(db, &c).await?;
    renew_loaded(db, paths, nginx, c, automatic, secrets, order).await
}

async fn renewal_order(
    db: &Db,
    c: &CertInfo,
) -> Result<Option<acme_store::AcmeOrderView>, AppError> {
    if c.source == "acme" {
        acme_store::latest_order_for_certificate(db, c.id).await
    } else {
        Ok(None)
    }
}

// 调用方在 RENEWALS 锁内加载并校验库存；不得重新按名称查找或改用另一个订单。
async fn renew_loaded(
    db: &Db,
    paths: CertPaths,
    nginx: WebsitePaths,
    c: CertInfo,
    automatic: bool,
    secrets: Option<&SecretStore>,
    order: Option<acme_store::AcmeOrderView>,
) -> Result<CertInfo, AppError> {
    let id = c.id;
    if c.managed {
        let input = IssueInput {
            days: ((c.valid_to - c.valid_from) / DAY) as u32,
            name: c.name,
            primary_domain: c.primary_domain,
            san_domains: c.san_domains,
            key_type: c.key_type,
            ..IssueInput::default()
        };
        return sign(db, paths, nginx, input, Some(id)).await;
    }
    if let (Some(order), Some(secrets)) = (order, secrets) {
        return acme::renew_builtin(db, paths, nginx, id, order, secrets).await;
    }
    if c.name.trim().is_empty() {
        return Err(invalid(
            "certificate_invalid_target",
            "单张证书续签目标不能为空",
        ));
    }
    let output = external_renew(&c.name, !automatic).await?;
    if !output.ok {
        return Err(invalid(
            "certificate_acme_failed",
            "ACME 续签失败，请检查客户端配置和验证记录",
        ));
    }
    let _guard = website::SITE_CHANGES.lock().await;
    let fresh = blocking(move || material::recheck(&paths, &c)).await?;
    db.with_conn(move |conn| {
        let old = store::get(conn, id)?;
        if fresh.info.valid_to <= old.valid_to {
            return Err(invalid(
                "certificate_not_renewed",
                "ACME 客户端未延长有效期，请检查续签条件",
            ));
        }
        if validate_bindings(conn, &fresh.info)? {
            website::test_and_reload(&nginx)?;
        }
        store::save(conn, &fresh)?;
        store::get(conn, id)
    })
    .await
}

/// 计划任务按名称复用同一续签路径；未入库的目标和空目标依旧交给原 ACME 客户端。
pub async fn renew_certificate(
    db: &Db,
    paths: &CertPaths,
    target: &str,
) -> Result<RenewOutput, AppError> {
    let target = target.trim();
    if !target.is_empty() {
        let name = target.to_owned();
        let id = db
            .with_conn(move |conn| {
                Ok(conn.query_row(
            "SELECT id FROM ssl_certificates WHERE name=?1 AND source IN ('selfsigned','acme')
             ORDER BY discovered LIMIT 1",[name],|row|row.get::<_,i64>(0)).optional()?)
            })
            .await?;
        if let Some(id) = id {
            let secrets = SecretStore::open(&crate::secret::default_data_dir()).ok();
            let c = renew_one_with_secrets(
                db,
                paths.clone(),
                WebsitePaths::from_env(),
                id,
                false,
                secrets.as_ref(),
            )
            .await?;
            return Ok(RenewOutput {
                ok: true,
                exit_code: 0,
                stdout: format!("已续签 {}，到期 Unix 时间：{}", c.name, c.valid_to),
                stderr: String::new(),
            });
        }
    }
    external_renew(target, false).await
}

pub fn start_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(6 * 3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let access = FileAccess {
            state,
            user_id: 0,
            actor: "system".into(),
            role: "admin".into(),
            ip: "".into(),
        };
        loop {
            ticker.tick().await;
            if !access.state.modules.is_enabled("certificate") {
                continue;
            }
            let started = Instant::now();
            let paths = CertPaths::from_env();
            let db = &access.state.db;
            let result = discover(db, paths.clone()).await;
            let Ok(list) = access
                .audited("certificate.scan", "scheduler", json!({}), started, result)
                .await
            else {
                continue;
            };
            let now = now_unix();
            let secrets = access
                .state
                .config
                .storage
                .db_path
                .parent()
                .map(SecretStore::open)
                .transpose()
                .ok()
                .flatten();
            for c in list.items.into_iter().filter(|c| c.due(now)) {
                let started = Instant::now();
                let result = renew_one_with_secrets(
                    db,
                    paths.clone(),
                    WebsitePaths::from_env(),
                    c.id,
                    true,
                    secrets.as_ref(),
                )
                .await;
                if let Err(err) = access
                    .audited(
                        "certificate.renew",
                        &c.id.to_string(),
                        json!({"automatic":true}),
                        started,
                        result,
                    )
                    .await
                {
                    tracing::warn!(
                        id = c.id,
                        code = err.code(),
                        "certificate auto-renew failed"
                    );
                }
            }
        }
    });
}

type Payload<T> = Result<Json<T>, JsonRejection>;
fn body<T>(payload: Payload<T>) -> Result<T, AppError> {
    payload
        .map(|Json(v)| v)
        .map_err(|_| invalid("bad_request", "请求内容格式错误"))
}

async fn list(access: FileAccess) -> Reply<CertList> {
    let started = Instant::now();
    let result = discover(&access.state.db, CertPaths::from_env()).await;
    let data = access
        .audited(
            "certificate.list",
            "certificates",
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn upload(access: FileAccess, payload: Payload<UploadInput>) -> Reply<CertInfo> {
    let started = Instant::now();
    let result = async {
        let mut input = body(payload)?;
        input.name = input.name.trim().to_ascii_lowercase();
        if !valid_name(&input.name) {
            return Err(invalid(
                "certificate_invalid_name",
                "证书名称需为 2-32 位小写字母、数字或连字符",
            ));
        }
        let prepared = blocking(move || material::upload(&CertPaths::from_env(), input)).await?;
        install(&access.state.db, WebsitePaths::from_env(), prepared, None).await
    }
    .await;
    created(&access, "certificate.upload", started, result).await
}

async fn issue(access: FileAccess, payload: Payload<IssueInput>) -> Reply<CertInfo> {
    let started = Instant::now();
    let result = async {
        sign(
            &access.state.db,
            CertPaths::from_env(),
            WebsitePaths::from_env(),
            body(payload)?,
            None,
        )
        .await
    }
    .await;
    created(&access, "certificate.issue", started, result).await
}

async fn created(
    access: &FileAccess,
    action: &str,
    started: Instant,
    result: Result<CertInfo, AppError>,
) -> Reply<CertInfo> {
    let target = result.as_ref().map(|c| c.name.clone()).unwrap_or_default();
    let data = access
        .audited(action, &target, json!({}), started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

struct RenewalSnapshot {
    cert: CertInfo,
    order: Option<acme_store::AcmeOrderView>,
    binding: String,
}

async fn can_manage_domain(access: &FileAccess, name: &str) -> Result<bool, AppError> {
    crate::resource_scope::is_resource_allowed(
        &access.state.db,
        access.user_id,
        &access.role,
        "website",
        name,
        "manage",
    )
    .await
}

async fn renewal_snapshot(access: &FileAccess, id: i64) -> Result<RenewalSnapshot, AppError> {
    use crate::{auth::sha256_hex, hub_common::encode};
    let db = &access.state.db;
    let (cert, pem_digest, sites) = db
        .with_conn(move |conn| {
            let cert = store::get(conn, id)?;
            cert.require_renewable()?;
            let pem_digest = conn.query_row(
                "SELECT cert_pem FROM ssl_certificates WHERE id=?1",
                [id],
                |r| Ok(sha256_hex(&r.get::<_, String>(0)?)),
            )?;
            let mut stmt = conn.prepare("SELECT * FROM websites WHERE ssl_cert=?1 ORDER BY id")?;
            let sites = stmt
                .query_map([&cert.path], website::row_to_site)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((cert, pem_digest, sites))
        })
        .await?;
    if cert.name.trim().is_empty() || !cert.has_key || !valid_domain(&cert.primary_domain) {
        return Err(invalid(
            "certificate_invalid_target",
            "证书库存中的续签目标或密钥信息不完整",
        ));
    }
    if !sites.is_empty() && !access.state.modules.is_enabled("website") {
        return Err(invalid(
            "website_disabled",
            "证书已绑定站点，请先启用网站模块",
        ));
    }
    // 所有受本次替换影响的站点都必须在管理作用域内；未绑定的域名不能借用
    // 另一站点的授权。站点 ID、域名与是否生效同时参与审批绑定。
    if sites.iter().any(|site| site.enabled) {
        crate::resource_scope::check_resource_access(
            db,
            access.user_id,
            &access.role,
            "service",
            "nginx.service",
            "manage",
        )
        .await?;
    }
    let denied = || {
        AppError::forbidden(
            "resource_forbidden",
            "证书涉及未授权管理的站点或域名".into(),
        )
    };
    for site in &sites {
        let mut permitted = can_manage_domain(access, &site.name).await?;
        for domain in &site.domains {
            if permitted {
                break;
            }
            permitted = can_manage_domain(access, domain).await?;
        }
        if !permitted {
            return Err(denied());
        }
    }
    for domain in cert.domains() {
        if !sites
            .iter()
            .any(|site| site.domains.iter().any(|d| d.eq_ignore_ascii_case(domain)))
            && !can_manage_domain(access, domain).await?
        {
            return Err(denied());
        }
    }
    let order = renewal_order(db, &cert).await?;
    let issuer = if let Some(order) = &order {
        if order.name != cert.name
            || order.domains.is_empty()
            || order
                .domains
                .iter()
                .any(|domain| !cert.domains().any(|d| d.eq_ignore_ascii_case(domain)))
        {
            return Err(invalid(
                "certificate_order_changed",
                "ACME 订单与库存证书不一致",
            ));
        }
        let account_id = order.account_id;
        let dns_id = order.dns_account_id;
        let revision = db.with_conn(move |conn| {
            let account = conn.query_row(
                "SELECT directory_url,account_url,updated_at,key_pem FROM ssl_acme_accounts WHERE id=?1", [account_id],
                |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,sha256_hex(&r.get::<_,String>(3)?)))
            ).optional()?.ok_or_else(|| invalid("acme_account_not_found", "ACME 账户不存在"))?;
            let dns = match dns_id {
                Some(id) => Some(conn.query_row(
                    "SELECT provider,updated_at,credentials FROM ssl_dns_accounts WHERE id=?1", [id],
                    |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?,sha256_hex(&r.get::<_,String>(2)?)))
                ).optional()?.ok_or_else(|| invalid("dns_account_not_found", "DNS 账户不存在"))?),
                None => None,
            };
            Ok((account, dns))
        }).await?;
        Some((order, revision))
    } else {
        None
    };
    let bindings: Vec<_> = sites
        .iter()
        .map(|s| (s.id, &s.name, &s.domains, s.enabled))
        .collect();
    let binding = sha256_hex(&encode(&(
        access.user_id,
        cert.id,
        &cert.name,
        &cert.path,
        &cert.source,
        cert.discovered,
        &cert.primary_domain,
        &cert.san_domains,
        &cert.key_type,
        cert.valid_from,
        cert.valid_to,
        cert.created_at,
        pem_digest,
        bindings,
        issuer,
        &cert.key_path,
    ))?);
    Ok(RenewalSnapshot {
        cert,
        order,
        binding,
    })
}

pub(crate) async fn renewal_binding(access: &FileAccess, id: i64) -> Result<String, AppError> {
    Ok(renewal_snapshot(access, id).await?.binding)
}

pub(crate) async fn renew_approved(
    access: &FileAccess,
    id: i64,
    approved: &str,
) -> Result<CertInfo, AppError> {
    manual_renew(access, id, Some(approved)).await
}

async fn checked_renewal(
    access: &FileAccess,
    id: i64,
    approved: &str,
    secrets: Option<&SecretStore>,
) -> Result<CertInfo, AppError> {
    let _guard = RENEWALS.lock().await;
    let RenewalSnapshot {
        cert,
        order,
        binding,
    } = renewal_snapshot(access, id).await?;
    if binding != approved || !access.state.modules.is_enabled("certificate") {
        return Err(invalid(
            "tool_binding_changed",
            "证书或绑定信息已变化，请重新审批",
        ));
    }
    if order.is_some() && secrets.is_none() {
        return Err(invalid(
            "certificate_acme_unavailable",
            "内置 ACME 凭据不可用，未执行续签",
        ));
    }
    let previous = cert.valid_to;
    let paths = CertPaths::from_env();
    let db = &access.state.db;
    let renewed = renew_loaded(
        db,
        paths.clone(),
        WebsitePaths::from_env(),
        cert,
        false,
        secrets,
        order,
    )
    .await?;
    let unverified = || {
        invalid(
            "certificate_renewal_unverified",
            "已执行续签，但未能复核证书和有效期，请检查证书库存",
        )
    };
    let checked = blocking(move || material::recheck(&paths, &renewed))
        .await
        .map_err(|_| unverified())?;
    let saved = db
        .with_conn(move |conn| {
            let saved = store::get(conn, id)?;
            let matches: bool = conn.query_row(
                "SELECT cert_pem=?1 FROM ssl_certificates WHERE id=?2",
                params![checked.pem, id],
                |r| r.get(0),
            )?;
            if !matches
                || saved.path != checked.info.path
                || saved.valid_to != checked.info.valid_to
                || saved.valid_to <= previous
                || !(saved.valid_from..saved.valid_to).contains(&now_unix())
            {
                return Err(unverified());
            }
            Ok(saved)
        })
        .await
        .map_err(|_| unverified())?;
    Ok(saved)
}

async fn renew(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply<CertInfo> {
    let data = manual_renew(&access, id, None).await?;
    Ok(Json(ApiResponse { data }))
}

async fn manual_renew(
    access: &FileAccess,
    id: i64,
    approved: Option<&str>,
) -> Result<CertInfo, AppError> {
    let started = Instant::now();
    let secrets = access
        .state
        .config
        .storage
        .db_path
        .parent()
        .map(SecretStore::open)
        .transpose()
        .ok()
        .flatten();
    let result = if let Some(approved) = approved {
        checked_renewal(access, id, approved, secrets.as_ref()).await
    } else {
        renew_one_with_secrets(
            &access.state.db,
            CertPaths::from_env(),
            WebsitePaths::from_env(),
            id,
            false,
            secrets.as_ref(),
        )
        .await
    };
    access
        .audited(
            "certificate.renew",
            &id.to_string(),
            json!({"automatic":false}),
            started,
            result,
        )
        .await
}

async fn auto_renew(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Payload<AutoInput>,
) -> Reply<CertInfo> {
    let started = Instant::now();
    let mut detail = json!({});
    let result = async {
        let input = body(payload)?;
        detail["auto_renew"] = json!(input.auto_renew);
        set_auto(&access.state.db, id, input.auto_renew).await
    }
    .await;
    let data = access
        .audited(
            "certificate.auto_renew",
            &id.to_string(),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn bind(
    access: FileAccess,
    AxumPath(id): AxumPath<i64>,
    payload: Payload<BindInput>,
) -> Reply<CertInfo> {
    let started = Instant::now();
    let mut detail = json!({});
    let result = async {
        let input = body(payload)?;
        detail["website_id"] = json!(input.website_id);
        if !access.state.modules.is_enabled("website") {
            return Err(invalid("website_disabled", "请先启用网站管理模块"));
        }
        bind_site(
            &access.state.db,
            CertPaths::from_env(),
            WebsitePaths::from_env(),
            id,
            input.website_id,
        )
        .await
    }
    .await;
    let data = access
        .audited("certificate.bind", &id.to_string(), detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove(access: FileAccess, AxumPath(id): AxumPath<i64>) -> Reply {
    let started = Instant::now();
    let result = delete_managed(&access.state.db, CertPaths::from_env(), id).await;
    access
        .audited(
            "certificate.delete",
            &id.to_string(),
            json!({}),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"deleted":true}),
    }))
}
