//! 证书管理模块：扫描本机 TLS 证书、跟踪到期状态、签发与删除面板自签证书。
//!
//! 证书解析统一调用 `openssl x509`，签发调用 `openssl req -x509`；
//! 可执行文件、扫描目录与自签目录均可通过环境变量覆盖（测试与定制部署）。

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{Path as AxumPath, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess},
    audit::sanitize_text,
    error::AppError,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/certificates", get(list))
        .route("/certificates/self-signed", post(issue_self_signed_handler))
        .route("/certificates/{name}", axum::routing::delete(remove))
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

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CertInfo {
    pub name: String,
    pub path: String,
    pub subject: String,
    pub issuer: String,
    pub domains: Vec<String>,
    pub not_before: i64,
    pub not_after: i64,
    pub days_left: i64,
    pub status: String,
    pub managed: bool,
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

#[derive(Deserialize)]
pub struct IssueInput {
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub days: u32,
}

// ---------------------------------------------------------------------------
// 校验与时间解析
// ---------------------------------------------------------------------------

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

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 解析 `openssl x509 -dates` 的时间格式，如 `Apr  1 00:00:00 2026 GMT`。
pub fn parse_openssl_time(raw: &str) -> Option<i64> {
    let text = raw.trim();
    let text = text
        .strip_prefix("notAfter=")
        .or_else(|| text.strip_prefix("notBefore="))
        .unwrap_or(text)
        .trim()
        .trim_end_matches(" GMT");
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 4 {
        return None;
    }
    let month = match parts[0].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let day: i64 = parts[1].parse().ok()?;
    let time: Vec<&str> = parts[2].split(':').collect();
    if time.len() != 3 {
        return None;
    }
    let (h, mi, s): (i64, i64, i64) = (
        time[0].parse().ok()?,
        time[1].parse().ok()?,
        time[2].parse().ok()?,
    );
    let year: i64 = parts[3].parse().ok()?;
    Some(days_from_civil(year, month, day) * 86400 + h * 3600 + mi * 60 + s)
}

fn field_value(line: &str, key: &str) -> String {
    let rest = line.trim();
    let rest = rest
        .strip_prefix(&format!("{key}="))
        .or_else(|| rest.strip_prefix(&format!("{key} = ")))
        .unwrap_or(rest);
    rest.split(',')
        .find_map(|part| {
            let part = part.trim();
            let (k, v) = part.split_once('=')?;
            (k.trim() == "CN").then(|| v.trim().to_string())
        })
        .unwrap_or_else(|| rest.trim().to_string())
}

/// 解析 `openssl x509 -noout -subject -issuer -dates -ext subjectAltName` 的输出。
pub fn parse_cert_text(
    name: &str,
    path: &str,
    text: &str,
    now: i64,
    managed: bool,
) -> Option<CertInfo> {
    let mut subject = String::new();
    let mut issuer = String::new();
    let mut not_before = None;
    let mut not_after = None;
    let mut domains: Vec<String> = Vec::new();
    let mut in_san = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("subject=") {
            subject = field_value(trimmed, "subject");
            in_san = false;
        } else if trimmed.starts_with("issuer=") {
            issuer = field_value(trimmed, "issuer");
            in_san = false;
        } else if trimmed.starts_with("notBefore=") {
            not_before = parse_openssl_time(trimmed);
            in_san = false;
        } else if trimmed.starts_with("notAfter=") {
            not_after = parse_openssl_time(trimmed);
            in_san = false;
        } else if trimmed.starts_with("X509v3 Subject Alternative Name") {
            in_san = true;
        } else if in_san {
            if trimmed.is_empty() {
                in_san = false;
                continue;
            }
            for part in trimmed.split(',') {
                if let Some(domain) = part.trim().strip_prefix("DNS:") {
                    let domain = domain.trim().to_ascii_lowercase();
                    if !domain.is_empty() && !domains.contains(&domain) {
                        domains.push(domain);
                    }
                }
            }
            in_san = false;
        }
    }
    let not_before = not_before?;
    let not_after = not_after?;
    if domains.is_empty() && !subject.is_empty() {
        domains.push(subject.to_ascii_lowercase());
    }
    let days_left = (not_after - now).div_euclid(86400);
    let status = if days_left < 0 {
        "expired"
    } else if days_left <= 30 {
        "expiring"
    } else {
        "ok"
    };
    Some(CertInfo {
        name: name.to_string(),
        path: path.to_string(),
        subject,
        issuer,
        domains,
        not_before,
        not_after,
        days_left,
        status: status.to_string(),
        managed,
    })
}

// ---------------------------------------------------------------------------
// openssl 执行层
// ---------------------------------------------------------------------------

fn run_openssl(paths: &CertPaths, args: &[&str]) -> Result<(i32, String, String), AppError> {
    let mut attempt = 0;
    let output = loop {
        match Command::new(&paths.openssl_bin).args(args).output() {
            Ok(output) => break output,
            Err(e) if e.raw_os_error() == Some(26) && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => {
                return Err(AppError::api(
                    StatusCode::BAD_REQUEST,
                    "openssl_unavailable",
                    format!("无法执行 OpenSSL（{}）：{e}", paths.openssl_bin.display()),
                ));
            }
        }
    };
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

fn parse_cert_file(
    paths: &CertPaths,
    path: &Path,
    name: &str,
    now: i64,
    managed: bool,
) -> Option<CertInfo> {
    let path_str = path.to_string_lossy().to_string();
    let args = [
        "x509",
        "-in",
        &path_str,
        "-noout",
        "-subject",
        "-issuer",
        "-dates",
        "-ext",
        "subjectAltName",
    ];
    let (code, stdout, _stderr) = run_openssl(paths, &args).ok()?;
    if code != 0 {
        return None;
    }
    parse_cert_text(name, &path_str, &stdout, now, managed)
}

fn cert_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("pem" | "crt" | "cer")
    )
}

/// 扫描全部配置目录下的证书文件。
pub fn scan_certs(paths: &CertPaths, now: i64) -> Vec<CertInfo> {
    let mut out: Vec<CertInfo> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let issue_dir = fs::canonicalize(&paths.issue_dir).ok();
    let mut dirs: Vec<PathBuf> = paths.dirs.clone();
    if !dirs.contains(&paths.issue_dir) {
        dirs.push(paths.issue_dir.clone());
    }
    for dir in &dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !cert_extension(&path) {
                continue;
            }
            if fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024) {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("cert")
                .to_string();
            let managed = issue_dir.as_ref().is_some_and(|d| {
                path.parent()
                    .and_then(|p| fs::canonicalize(p).ok())
                    .as_ref()
                    == Some(d)
            }) || path.parent() == Some(paths.issue_dir.as_path());
            let key = path.to_string_lossy().to_string();
            if seen.contains(&key) {
                continue;
            }
            if let Some(info) = parse_cert_file(paths, &path, &name, now, managed) {
                seen.push(key);
                out.push(info);
            }
        }
    }
    out.sort_by_key(|c| c.not_after);
    out
}

/// 探测 OpenSSL 是否可用与版本号。
pub fn openssl_status(paths: &CertPaths) -> OpenSslStatus {
    match run_openssl(paths, &["version"]) {
        Ok((0, stdout, _)) => OpenSslStatus {
            available: true,
            version: stdout.trim().to_string(),
        },
        Ok((_, stdout, stderr)) => OpenSslStatus {
            available: false,
            version: sanitize_text(if stdout.trim().is_empty() {
                &stderr
            } else {
                &stdout
            }),
        },
        Err(err) => OpenSslStatus {
            available: false,
            version: err.public_message(),
        },
    }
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
    for raw in &input.domains {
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

/// 签发自签证书到 issue_dir，返回证书信息。
pub fn issue_self_signed(
    paths: &CertPaths,
    name: &str,
    domains: &[String],
    days: u32,
) -> Result<CertInfo, AppError> {
    fs::create_dir_all(&paths.issue_dir).map_err(|e| {
        AppError::Internal(format!(
            "创建证书目录失败（{}）：{e}",
            paths.issue_dir.display()
        ))
    })?;
    let cert_path = paths.issue_dir.join(format!("{name}.crt"));
    let key_path = paths.issue_dir.join(format!("{name}.key"));
    let san = domains
        .iter()
        .map(|d| format!("DNS:{d}"))
        .collect::<Vec<_>>()
        .join(",");
    let subject = format!("/CN={}", domains[0]);
    let key_str = key_path.to_string_lossy().to_string();
    let cert_str = cert_path.to_string_lossy().to_string();
    let days_str = days.to_string();
    let args = [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-sha256",
        "-nodes",
        "-days",
        &days_str,
        "-keyout",
        &key_str,
        "-out",
        &cert_str,
        "-subj",
        &subject,
        "-addext",
        &format!("subjectAltName={san}"),
    ];
    let (code, _stdout, stderr) = run_openssl(paths, &args)?;
    if code != 0 {
        let _ = fs::remove_file(&cert_path);
        let _ = fs::remove_file(&key_path);
        return Err(invalid(
            "openssl_issue_failed",
            format!("证书签发失败：{}", sanitize_text(&stderr)),
        ));
    }
    let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
    parse_cert_file(paths, &cert_path, name, now_unix(), true).ok_or_else(|| {
        AppError::api(
            StatusCode::INTERNAL_SERVER_ERROR,
            "certificate_parse_failed",
            "证书已生成但解析失败，请检查 OpenSSL 输出",
        )
    })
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
        .output()
        .is_ok_and(|out| out.status.success())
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
    let child = match cmd.spawn() {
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
    let pid = child.id();
    let wait = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        child.wait_with_output(),
    )
    .await;
    match wait {
        Ok(Ok(out)) => RenewOutput {
            ok: out.status.success(),
            exit_code: out.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&out.stdout)
                .chars()
                .take(131_072)
                .collect(),
            stderr: String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(32_768)
                .collect(),
        },
        Ok(Err(e)) => RenewOutput {
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("等待 {program} 结束失败：{e}"),
        },
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = pid {
                unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
            }
            RenewOutput {
                ok: false,
                exit_code: 124,
                stdout: String::new(),
                stderr: format!("续签命令超时（{timeout_secs} 秒）"),
            }
        }
    }
}

/// 续签 SSL 证书：优先面板自签证书重新签发，其次 certbot / acme.sh；
/// 没有可用客户端时返回 `ssl_renew_unavailable` 与明确原因。
pub async fn renew_certificate(paths: &CertPaths, target: &str) -> Result<RenewOutput, AppError> {
    let target = target.trim();
    if target.len() > 253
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
    if !target.is_empty() && valid_name(target) {
        let managed = scan_certs(paths, now_unix())
            .into_iter()
            .find(|info| info.managed && info.name == target);
        if let Some(info) = managed {
            let p = paths.clone();
            let name = info.name.clone();
            let domains = info.domains.clone();
            let issued =
                tokio::task::spawn_blocking(move || issue_self_signed(&p, &name, &domains, 365))
                    .await
                    .map_err(|e| AppError::Internal(format!("certificate renew: {e}")))?;
            return match issued {
                Ok(issued) => Ok(RenewOutput {
                    ok: true,
                    exit_code: 0,
                    stdout: format!(
                        "已重新签发面板自签证书 {}（域名：{}，到期 Unix 时间：{}）",
                        issued.name,
                        issued.domains.join(", "),
                        issued.not_after
                    ),
                    stderr: String::new(),
                }),
                Err(e) => Ok(RenewOutput {
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: e.public_message(),
                }),
            };
        }
    }
    if tool_available("certbot") {
        let mut args: Vec<&str> = vec!["renew", "--non-interactive"];
        if !target.is_empty() {
            if !valid_name(target) {
                return Err(invalid(
                    "certificate_invalid_target",
                    "certbot 仅支持按证书名称续签，请填写证书名称或留空续签全部",
                ));
            }
            args.push("--cert-name");
            args.push(target);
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
            vec!["--renew", "-d", target]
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

/// 删除面板签发的证书（仅限 issue_dir 内）。
pub fn delete_managed(paths: &CertPaths, name: &str) -> Result<bool, AppError> {
    if !valid_name(name) {
        return Err(invalid("certificate_invalid_name", "证书名称不合法"));
    }
    let cert_path = paths.issue_dir.join(format!("{name}.crt"));
    let key_path = paths.issue_dir.join(format!("{name}.key"));
    let mut removed = false;
    for path in [&cert_path, &key_path] {
        if path.exists() {
            fs::remove_file(path).map_err(|e| {
                AppError::Internal(format!("删除证书文件失败（{}）：{e}", path.display()))
            })?;
            removed = true;
        }
    }
    if !removed {
        return Err(AppError::api(
            StatusCode::NOT_FOUND,
            "certificate_not_found",
            "证书不存在",
        ));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// 处理器
// ---------------------------------------------------------------------------

async fn list(_access: FileAccess) -> Reply<CertList> {
    let paths = CertPaths::from_env();
    let issue_dir = paths.issue_dir.to_string_lossy().to_string();
    let data = tokio::task::spawn_blocking(move || {
        let openssl = openssl_status(&paths);
        let items = if openssl.available {
            scan_certs(&paths, now_unix())
        } else {
            Vec::new()
        };
        CertList {
            openssl,
            issue_dir,
            items,
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("certificates.scan: {e}")))?;
    Ok(Json(ApiResponse { data }))
}

async fn issue_self_signed_handler(
    access: FileAccess,
    payload: Result<Json<IssueInput>, JsonRejection>,
) -> Reply<CertInfo> {
    let started = Instant::now();
    let Json(input) = payload.map_err(|_| invalid("bad_request", "请求内容格式错误"))?;
    let (name, domains, days) = validate_issue(&input)?;
    let paths = CertPaths::from_env();
    let target = name.clone();
    let detail = json!({ "name": name, "domains": domains, "days": days });
    let result =
        tokio::task::spawn_blocking(move || issue_self_signed(&paths, &name, &domains, days))
            .await
            .map_err(|e| AppError::Internal(format!("certificates.issue: {e}")))?;
    let data = access
        .audited("certificate.issue", &target, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn remove(access: FileAccess, AxumPath(name): AxumPath<String>) -> Reply<Value> {
    let started = Instant::now();
    let paths = CertPaths::from_env();
    let target = name.clone();
    let result = tokio::task::spawn_blocking(move || delete_managed(&paths, &name))
        .await
        .map_err(|e| AppError::Internal(format!("certificates.delete: {e}")))?;
    let data = access
        .audited(
            "certificate.delete",
            &target,
            json!({ "name": target }),
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({ "deleted": data }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("zaook-cert-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_openssl(dir: &Path) -> PathBuf {
        let script = dir.join("openssl");
        let body = "#!/bin/sh\n\
            if [ \"$1\" = \"version\" ]; then echo 'OpenSSL 3.0.13 30 Jan 2024 (Library: OpenSSL 3.0.13)'; exit 0; fi\n\
            if [ \"$1\" = \"req\" ]; then\n\
              out=\"\"; keyout=\"\"; while [ $# -gt 0 ]; do case \"$1\" in -out) shift; out=\"$1\";; -keyout) shift; keyout=\"$1\";; esac; shift; done\n\
              echo CERT > \"$out\"; echo KEY > \"$keyout\"; exit 0; fi\n\
            if [ \"$1\" = \"x509\" ]; then\n\
              echo 'subject=CN = demo.example.com'\n\
              echo 'issuer=CN = demo.example.com'\n\
              echo 'notBefore=Jan  1 00:00:00 2026 GMT'\n\
              echo 'notAfter=Apr  1 00:00:00 2026 GMT'\n\
              echo 'X509v3 Subject Alternative Name:'\n\
              echo '    DNS:demo.example.com, DNS:www.demo.example.com'\n\
              exit 0; fi\n\
            exit 1\n";
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn paths(dir: &Path) -> CertPaths {
        CertPaths {
            dirs: vec![dir.join("scan"), dir.join("issued")],
            issue_dir: dir.join("issued"),
            openssl_bin: fake_openssl(dir),
        }
    }

    #[test]
    fn parses_openssl_time_and_cert_text() {
        let ts = parse_openssl_time("notAfter=Apr  1 00:00:00 2026 GMT").unwrap();
        // 2026-04-01 00:00:00 UTC
        assert_eq!(ts, 1775001600);
        assert!(parse_openssl_time("garbage").is_none());

        let text = "subject=CN = demo.example.com, O = Demo\nissuer=CN = R3\nnotBefore=Jan  1 00:00:00 2026 GMT\nnotAfter=Apr  1 00:00:00 2026 GMT\nX509v3 Subject Alternative Name:\n    DNS:demo.example.com, DNS:www.demo.example.com\n";
        let now = ts - 10 * 86400;
        let info = parse_cert_text("demo", "/etc/ssl/demo.crt", text, now, false).unwrap();
        assert_eq!(info.subject, "demo.example.com");
        assert_eq!(info.issuer, "R3");
        assert_eq!(
            info.domains,
            vec!["demo.example.com", "www.demo.example.com"]
        );
        assert_eq!(info.days_left, 10);
        assert_eq!(info.status, "expiring");

        let expired = parse_cert_text("demo", "/x", text, ts + 86400, false).unwrap();
        assert_eq!(expired.status, "expired");
    }

    #[test]
    fn validates_issue_input() {
        let ok = IssueInput {
            name: "Demo-Site".into(),
            domains: vec!["demo.example.com".into(), "www.demo.example.com".into()],
            days: 0,
        };
        assert_eq!(
            validate_issue(&ok).unwrap(),
            (
                "demo-site".to_string(),
                vec![
                    "demo.example.com".to_string(),
                    "www.demo.example.com".to_string()
                ],
                365
            )
        );
        let bad_name = IssueInput {
            name: "x".into(),
            domains: vec!["a.example.com".into()],
            days: 30,
        };
        assert!(validate_issue(&bad_name).is_err());
        let bad_domain = IssueInput {
            name: "demo".into(),
            domains: vec!["bad domain".into()],
            days: 30,
        };
        assert!(validate_issue(&bad_domain).is_err());
        let bad_days = IssueInput {
            name: "demo".into(),
            domains: vec!["a.example.com".into()],
            days: 5000,
        };
        assert!(validate_issue(&bad_days).is_err());
    }

    #[test]
    fn scan_issue_and_delete_managed_certificates() {
        let dir = temp_dir("scan");
        let p = paths(&dir);
        fs::create_dir_all(&p.issue_dir).unwrap();
        fs::create_dir_all(&p.dirs[0]).unwrap();
        fs::write(p.dirs[0].join("system.pem"), "CERT").unwrap();
        fs::write(p.dirs[0].join("readme.txt"), "ignored").unwrap();

        let items = scan_certs(&p, 1775001600 - 40 * 86400);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "system");
        assert!(!items[0].managed);

        let status = openssl_status(&p);
        assert!(status.available);
        assert!(status.version.starts_with("OpenSSL 3"));

        let issued = issue_self_signed(
            &p,
            "demo",
            &[
                "demo.example.com".to_string(),
                "www.demo.example.com".to_string(),
            ],
            365,
        )
        .unwrap();
        assert!(issued.managed);
        assert!(p.issue_dir.join("demo.crt").exists());
        let mode = fs::metadata(p.issue_dir.join("demo.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let items = scan_certs(&p, 1775001600 - 10 * 86400);
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|c| c.name == "demo" && c.managed));

        assert!(delete_managed(&p, "demo").unwrap());
        assert!(!p.issue_dir.join("demo.crt").exists());
        assert!(delete_managed(&p, "demo").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
