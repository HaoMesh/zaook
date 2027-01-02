//! 证书和密钥只在宿主机处理。命令行不携带密钥，不向用户返回解析器的原始错误。
use axum::http::StatusCode;
use std::{
    collections::HashSet,
    ffi::CString,
    fs,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

use super::{CertInfo, CertPaths, OpenSslStatus, UploadInput, invalid, now_unix, valid_domain};
use crate::{audit::sanitize_text, auth::random_hex, error::AppError};

pub(crate) const PRIVATE_DIR: &str = ".zaook-ssl";

pub(super) struct Material {
    pub info: CertInfo,
    pub pem: String,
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
pub(super) fn parse_openssl_time(raw: &str) -> Option<i64> {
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
pub(super) fn parse_cert_text(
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
                if let Some(domain) = part
                    .trim()
                    .strip_prefix("DNS:")
                    .or_else(|| part.trim().strip_prefix("IP Address:"))
                {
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
    let (days_left, status) = super::validity(not_after, now);
    let primary_domain = domains.first()?.clone();
    Some(CertInfo {
        name: name.to_owned(),
        path: path.to_owned(),
        subject,
        issuer,
        primary_domain,
        san_domains: domains.into_iter().skip(1).collect(),
        valid_from: not_before,
        valid_to: not_after,
        days_left,
        status,
        managed,
        key_type: algorithm(text),
        ..CertInfo::default()
    })
}

fn algorithm(text: &str) -> String {
    let bits = text
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("Public-Key: (")?
                .split_whitespace()
                .next()
        })
        .unwrap_or("");
    let id = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Public Key Algorithm: "))
        .unwrap_or("—");
    match id {
        "rsaEncryption" | "rsassaPss" => format!("RSA{bits}"),
        "id-ecPublicKey" => format!("EC{bits}"),
        _ => id.into(),
    }
}

pub(super) fn run_openssl(
    paths: &CertPaths,
    args: &[&str],
) -> Result<(i32, String, String), AppError> {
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

pub(super) fn openssl(
    paths: &CertPaths,
    args: &[&str],
    message: &'static str,
) -> Result<String, AppError> {
    let (code, out, _) = run_openssl(paths, args)?;
    if code != 0 {
        return Err(invalid("certificate_openssl_error", message));
    }
    Ok(out)
}

fn pem_blocks(mut raw: &str, label: &str) -> Option<usize> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut count = 0;
    while !raw.trim().is_empty() {
        let (body, tail) = raw.trim_start().strip_prefix(&begin)?.split_once(&end)?;
        if body.trim().is_empty()
            || !body.bytes().all(|b| {
                b.is_ascii_alphanumeric() || b.is_ascii_whitespace() || b"+/=".contains(&b)
            })
        {
            return None;
        }
        count += 1;
        raw = tail;
    }
    (count > 0).then_some(count)
}

fn path_str(path: &Path) -> Result<&str, AppError> {
    path.to_str()
        .ok_or_else(|| invalid("certificate_invalid_path", "证书路径无效"))
}

fn inspect(
    paths: &CertPaths,
    name: &str,
    cert: &Path,
    key: &Path,
    source: &str,
    discovered: bool,
) -> Result<Material, AppError> {
    if !cert.is_file() || fs::metadata(cert)?.len() > 1024 * 1024 {
        return Err(invalid(
            "certificate_invalid_pem",
            "证书文件不存在或超过 1 MiB",
        ));
    }
    let pem = fs::read_to_string(cert)?;
    let blocks = pem_blocks(&pem, "CERTIFICATE").ok_or_else(|| {
        invalid(
            "certificate_invalid_pem",
            "请提供 PEM 格式的证书链，不要包含私钥或其他内容",
        )
    })?;
    let path = path_str(cert)?;
    if blocks > 1 {
        openssl(
            paths,
            &[
                "crl2pkcs7",
                "-nocrl",
                "-certfile",
                path,
                "-out",
                "/dev/null",
            ],
            "证书链格式错误",
        )?;
    }
    let output = openssl(
        paths,
        &[
            "x509",
            "-in",
            path,
            "-noout",
            "-subject",
            "-issuer",
            "-dates",
            "-ext",
            "subjectAltName",
            "-text",
            "-pubkey",
        ],
        "无法解析 X.509 证书",
    )?;
    let mut info = parse_cert_text(name, path, &output, now_unix(), source == "selfsigned")
        .ok_or_else(|| invalid("certificate_parse_failed", "无法解析证书域名或有效期"))?;
    if !discovered && (!valid_domain(&info.primary_domain) || info.valid_from >= info.valid_to) {
        return Err(invalid(
            "certificate_invalid_leaf",
            "请将含有效域名的站点证书放在证书链首位",
        ));
    }
    if key.is_file() {
        info.key_path = path_str(key)?.to_owned();
        info.has_key = true;
    }
    info.discovered = discovered;
    info.source = source.into();
    if !discovered {
        check_key(paths, &info, &output)?;
    }
    Ok(Material { info, pem })
}

fn check_key(paths: &CertPaths, info: &CertInfo, cert_text: &str) -> Result<(), AppError> {
    if !info.has_key || fs::metadata(&info.key_path)?.len() > 128 * 1024 {
        return Err(invalid(
            "certificate_missing_key",
            "缺少匹配的私钥或私钥文件过大",
        ));
    }
    let public = openssl(
        paths,
        &[
            "pkey",
            "-in",
            &info.key_path,
            "-passin",
            "pass:",
            "-check",
            "-pubout",
        ],
        "私钥解析或校验失败，请提供未加密的 PEM 私钥",
    )?;
    fn block(s: &str) -> Option<&str> {
        s.split_once("-----BEGIN PUBLIC KEY-----")
            .and_then(|(_, v)| v.split_once("-----END PUBLIC KEY-----"))
            .map(|(v, _)| v.trim())
    }
    if block(&public).is_none_or(|key| block(cert_text) != Some(key)) {
        return Err(invalid("certificate_key_mismatch", "证书与私钥不匹配"));
    }
    Ok(())
}

pub(super) fn recheck(paths: &CertPaths, c: &CertInfo) -> Result<Material, AppError> {
    let material = inspect(
        paths,
        &c.name,
        Path::new(&c.path),
        Path::new(&c.key_path),
        &c.source,
        c.discovered,
    )?;
    if c.discovered {
        let public = openssl(
            paths,
            &["x509", "-in", &c.path, "-noout", "-pubkey"],
            "无法读取证书公钥",
        )?;
        check_key(paths, &material.info, &public)?;
    }
    Ok(material)
}

pub(super) fn scan(paths: &CertPaths) -> Vec<Material> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for dir in paths.dirs.iter().chain([&paths.issue_dir]) {
        if !seen.insert(dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let found = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                // certbot 的 live/<lineage>/ 下有四个链接，只导入服务器完整链。
                let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                inspect(
                    paths,
                    name,
                    &path.join("fullchain.pem"),
                    &path.join("privkey.pem"),
                    "acme",
                    true,
                )
            } else if matches!(
                path.extension().and_then(|x| x.to_str()),
                Some("crt" | "cer" | "pem")
            ) && !matches!(stem, "privkey" | "key")
            {
                let key = if stem == "fullchain" {
                    dir.join("privkey.pem")
                } else {
                    path.with_extension("key")
                };
                inspect(paths, stem, &path, &key, "upload", true)
            } else {
                continue;
            };
            if let Ok(material) = found {
                result.push(material);
            }
        }
    }
    result
}

// 每张证书使用独立目录。先生成、校验证书对，最后一次 renameat2 原子交换整对文件。
// 指定目录不可使用软链接，临时目录和被替换的旧私钥由同一生命周期负责清理。
pub(super) struct Stage(pub PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::error!(kind = ?e.kind(), "certificate staging cleanup failed");
        }
    }
}

impl Stage {
    pub fn new(paths: &CertPaths) -> Result<Self, AppError> {
        let root = paths.issue_dir.join(PRIVATE_DIR);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        if !root.symlink_metadata()?.is_dir() {
            return Err(invalid(
                "certificate_unsafe_store",
                "面板证书目录不能是符号链接",
            ));
        }
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let path = root.join(format!(".stage-{}", random_hex(16)));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }

    pub fn swap(&self, dest: &Path, replace: bool) -> Result<(), AppError> {
        let c_path = |p: &Path| {
            CString::new(p.as_os_str().as_bytes())
                .map_err(|_| invalid("certificate_invalid_path", "证书路径无效"))
        };
        let from = c_path(&self.0)?;
        let to = c_path(dest)?;
        let flags = if replace {
            libc::RENAME_EXCHANGE
        } else {
            libc::RENAME_NOREPLACE
        };
        // SAFETY: 字符串在系统调用期间保持有效，两个目录都在同一个受控文件系统。
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                flags,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}

pub(super) fn destination(paths: &CertPaths, name: &str) -> PathBuf {
    paths
        .issue_dir
        .join(PRIVATE_DIR)
        .join(format!("leaf-{name}"))
}

pub(super) struct Prepared {
    pub stage: Stage,
    pub material: Material,
    pub dest: PathBuf,
}

pub(super) fn finish(
    paths: &CertPaths,
    stage: Stage,
    name: &str,
    source: &str,
) -> Result<Prepared, AppError> {
    let cert = stage.0.join("cert.pem");
    let key = stage.0.join("key.pem");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    let mut material = inspect(paths, name, &cert, &key, source, false)?;
    let dest = destination(paths, name);
    material.info.path = path_str(&dest.join("cert.pem"))?.to_owned();
    material.info.key_path = path_str(&dest.join("key.pem"))?.to_owned();
    Ok(Prepared {
        stage,
        material,
        dest,
    })
}

pub(super) fn upload(paths: &CertPaths, input: UploadInput) -> Result<Prepared, AppError> {
    let key = input.key_pem.trim();
    if key.len() > 128 * 1024
        || !["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"]
            .iter()
            .any(|label| pem_blocks(key, label) == Some(1))
    {
        return Err(invalid(
            "certificate_invalid_key",
            "请提供一份未加密的 PEM 私钥",
        ));
    }
    let stage = Stage::new(paths)?;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(stage.0.join("key.pem"))?
        .write_all(input.key_pem.as_bytes())?;
    fs::write(stage.0.join("cert.pem"), input.cert_pem)?;
    finish(paths, stage, &input.name, "upload")
}

fn ensure_ca(paths: &CertPaths, days: u32) -> Result<PathBuf, AppError> {
    let dir = paths.issue_dir.join(PRIVATE_DIR).join("ca");
    if !dir.try_exists()? {
        let stage = Stage::new(paths)?;
        let key = stage.0.join("ca.key");
        openssl(
            paths,
            &[
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:secp384r1",
                "-nodes",
                "-sha384",
                "-days",
                "7305",
                "-subj",
                "/CN=Zaook Local Root CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout",
                path_str(&key)?,
                "-out",
                path_str(&stage.0.join("ca.crt"))?,
            ],
            "生成本地根 CA 失败",
        )?;
        fs::set_permissions(key, fs::Permissions::from_mode(0o600))?;
        stage.swap(&dir, false)?;
    }
    openssl(
        paths,
        &[
            "x509",
            "-in",
            path_str(&dir.join("ca.crt"))?,
            "-noout",
            "-checkend",
            &(days * 86400).to_string(),
        ],
        "根 CA 有效期不足，请检查根证书或缩短签发时长",
    )?;
    Ok(dir)
}

pub(super) fn issue(
    paths: &CertPaths,
    name: &str,
    domains: &[String],
    days: u32,
    key_type: &str,
) -> Result<Prepared, AppError> {
    let algorithm: &[&str] = match key_type {
        "RSA2048" => &["rsa:2048"],
        "RSA3072" => &["rsa:3072"],
        "RSA4096" => &["rsa:4096"],
        "EC256" => &["ec", "-pkeyopt", "ec_paramgen_curve:prime256v1"],
        "EC384" => &["ec", "-pkeyopt", "ec_paramgen_curve:secp384r1"],
        _ => return Err(invalid("certificate_invalid_algorithm", "不支持该密钥算法")),
    };
    let stage = Stage::new(paths)?;
    let ca = ensure_ca(paths, days)?;
    let csr = stage.0.join("request.csr");
    let key = stage.0.join("key.pem");
    let cert = stage.0.join("cert.pem");
    let ext = stage.0.join("extensions");
    let san = domains
        .iter()
        .map(|domain| {
            if domain.parse::<std::net::IpAddr>().is_ok() {
                format!("IP:{domain}")
            } else {
                format!("DNS:{domain}")
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    fs::write(
        &ext,
        format!(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName={san}\n"
        ),
    )?;
    let cn = if domains[0].len() <= 64 {
        &domains[0]
    } else {
        "Zaook TLS"
    };
    let subject = format!("/CN={cn}");
    let mut args = vec!["req", "-new", "-nodes", "-newkey"];
    args.extend_from_slice(algorithm);
    args.extend([
        "-subj",
        &subject,
        "-keyout",
        path_str(&key)?,
        "-out",
        path_str(&csr)?,
    ]);
    openssl(paths, &args, "生成站点证书请求失败")?;
    openssl(
        paths,
        &[
            "x509",
            "-req",
            "-in",
            path_str(&csr)?,
            "-CA",
            path_str(&ca.join("ca.crt"))?,
            "-CAkey",
            path_str(&ca.join("ca.key"))?,
            "-set_serial",
            &format!("0x{}", random_hex(16)),
            "-sha256",
            "-days",
            &days.to_string(),
            "-extfile",
            path_str(&ext)?,
            "-out",
            path_str(&cert)?,
        ],
        "本地 CA 签发失败",
    )?;
    openssl(
        paths,
        &[
            "verify",
            "-purpose",
            "sslserver",
            "-CAfile",
            path_str(&ca.join("ca.crt"))?,
            path_str(&cert)?,
        ],
        "证书链校验失败",
    )?;
    fs::remove_file(ext)?;
    fs::remove_file(csr)?;
    finish(paths, stage, name, "selfsigned")
}
