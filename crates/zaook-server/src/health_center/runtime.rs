//! Each probe has a short deadline and a single-flight cache. Recheck permissions,
//! module state and resource scope on every request, including cache hits.
use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::LazyLock,
    time::{Duration, Instant},
};

use tokio::{io::AsyncReadExt, process::Command, sync::Mutex, time::timeout};

use crate::{auth::now_unix, firewall, hub::Access, resource_scope};

use super::{CHECKS, Check, Finding, HealthCheck, machine, services, sites, unknown};

const DEADLINE: Duration = Duration::from_secs(4);

#[derive(PartialEq)]
struct Source {
    started_at: Instant,
    // Only scoped results depend on the caller. Unrestricted results are
    // host-wide measurements and contain no owner or resource identifiers.
    scope: Option<(i64, Vec<String>)>,
}

struct Cached {
    source: Source,
    measured: Instant,
    checked_at: i64,
    finding: Finding,
}

type Cache = Mutex<VecDeque<Cached>>;
static CACHES: LazyLock<HashMap<&'static str, Cache>> =
    LazyLock::new(|| CHECKS.iter().map(|c| (c.0, Cache::default())).collect());

fn module(id: &str) -> &'static str {
    match id {
        "website.health.read" => "website",
        "docker.usage.read" => "docker",
        "firewall.status.read" => "firewall",
        "ssh.status.read" => "ssh",
        _ => "ops",
    }
}

fn resource(id: &str) -> Option<&'static str> {
    match id {
        "website.health.read" => Some("website"),
        "docker.usage.read" => Some("docker"),
        "services.list" | "services.dependencies.read" | "service.logs.read" => Some("service"),
        _ => None,
    }
}

pub(super) async fn inspect(access: &Access, check: Check) -> HealthCheck {
    if !access.state.modules.is_enabled(module(check.0)) {
        return HealthCheck::new(
            check,
            ("disabled", "对应模块已停用，可在应用中心启用。".into()),
        );
    }
    timeout(DEADLINE, cached(access, check))
        .await
        .unwrap_or_else(|_| HealthCheck::new(check, unknown("本机检查超时或正在忙，请稍后重试。")))
}

async fn cached(access: &Access, check: Check) -> HealthCheck {
    let id = check.0;
    let state = &access.state;
    let allowed = if let Some(kind) = resource(id) {
        match resource_scope::allowed_resource_ids(&state.db, access.user_id, &access.role, kind)
            .await
        {
            Ok(Some(ids)) if !ids.iter().any(|v| v == "*") => Some(ids),
            Ok(_) => None,
            Err(_) => {
                return HealthCheck::new(check, unknown("无法确认资源授权范围，未执行检查。"));
            }
        }
    } else {
        None
    };
    if id == "docker.usage.read" && allowed.is_some() {
        return HealthCheck::new(
            check,
            unknown("Docker 磁盘统计为整机数据，当前资源授权范围不足。"),
        );
    }
    let source = Source {
        started_at: state.started_at,
        scope: allowed.map(|ids| (access.user_id, ids)),
    };
    let ttl = Duration::from_secs(match id {
        "docker.usage.read" => 60,
        "ports.list" | "processes.list" => 10,
        _ => 30,
    });
    let mut entries = CACHES[id].lock().await;
    entries.retain(|item| item.measured.elapsed() < ttl);
    if let Some(hit) = entries.iter().find(|item| item.source == source) {
        let mut result = HealthCheck::new(check, hit.finding.clone());
        result.checked_at = hit.checked_at;
        return result;
    }
    // Limit even canceled or timed-out requests. Dropping the future leaves
    // only a short-lived unknown result, never a stale previously healthy one.
    if entries.len() == 16 {
        entries.pop_front();
    }
    entries.push_back(Cached {
        source,
        measured: Instant::now(),
        checked_at: now_unix(),
        finding: unknown("上次本机检查未完成，请稍后重试。"),
    });
    let slot = entries.back_mut().unwrap();
    let scope = slot.source.scope.as_ref().map(|(_, ids)| ids.as_slice());
    let finding = match id {
        "website.health.read" => sites::inspect(state, scope).await,
        "docker.usage.read" => docker().await,
        "firewall.status.read" => firewall_state(firewall::status_snapshot().await),
        "ssh.status.read" => ssh().await,
        "processes.list" => machine::processes().await,
        "ports.list" => tokio::task::spawn_blocking(machine::ports)
            .await
            .unwrap_or_else(|_| unknown("无法读取本机监听端口。")),
        "services.list" | "services.dependencies.read" | "service.logs.read" => {
            services::inspect(id, scope).await
        }
        _ => unreachable!("selected checks come from CHECKS"),
    };
    let result = HealthCheck::new(check, finding.clone());
    slot.checked_at = result.checked_at;
    slot.finding = finding;
    result
}

// Fixed programs and arguments only. No shell, inherited Docker context,
// remote system bus, stdin, diagnostics or unbounded command output.
pub(super) async fn output(cmd: &mut Command, limit: u64) -> Option<String> {
    let mut child = cmd
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = String::new();
    let n = child
        .stdout
        .take()?
        .take(limit + 1)
        .read_to_string(&mut stdout)
        .await
        .ok()?;
    if n as u64 > limit || !child.wait().await.ok()?.success() {
        return None;
    }
    Some(stdout)
}

async fn docker() -> Finding {
    let out = output(
        Command::new(crate::docker::binary()).args([
            "--host",
            "unix:///var/run/docker.sock",
            "system",
            "df",
            "--format",
            "{{.Type}}|{{.Size}}",
        ]),
        4096,
    )
    .await;
    out.as_deref()
        .and_then(disk_sizes)
        .unwrap_or_else(|| unknown("无法读取本机 Docker 磁盘统计，请检查本地守护进程与权限。"))
}

fn disk_sizes(text: &str) -> Option<Finding> {
    let mut sizes = [None; 4];
    for line in text.lines() {
        let (kind, size) = line.split_once('|')?;
        let size = size.trim();
        let index = match kind.trim() {
            "Images" => 0,
            "Containers" => 1,
            "Local Volumes" => 2,
            "Build Cache" => 3,
            _ => return None,
        };
        let separator = size.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (n, unit) = size.split_at(separator);
        let scale = match unit.trim() {
            "B" => 1.,
            "kB" | "KB" => 1e3,
            "MB" => 1e6,
            "GB" => 1e9,
            "TB" => 1e12,
            "PB" => 1e15,
            _ => return None,
        };
        let mb = n.parse::<f64>().ok()? * scale / 1e6;
        if !mb.is_finite() || sizes[index].replace(mb).is_some() {
            return None;
        }
    }
    let [Some(images), Some(containers), Some(volumes), cache] = sizes else {
        return None;
    };
    let mut detail = format!(
        "本机 Docker 分类用量（约 MB）：镜像 {images:.2}、容器 {containers:.2}、本地卷 {volumes:.2}"
    );
    if let Some(cache) = cache {
        detail.push_str(&format!("、构建缓存 {cache:.2}"));
    }
    detail.push_str("。仅表示统计成功，不代表分区余量。");
    Some(("ok", detail))
}

fn firewall_state(snapshot: firewall::Status) -> Finding {
    if !snapshot.available || snapshot.backend == firewall::Backend::None {
        return unknown("无法确认防火墙运行状态，请检查本机后端和权限。");
    }
    let backend = match snapshot.backend {
        firewall::Backend::Nftables => "nftables 面板自管入站链",
        _ => snapshot.backend.as_str(),
    };
    if snapshot.active {
        (
            "ok",
            format!("{backend} 已激活。仅核对该后端运行状态，不验证防护效果。"),
        )
    } else {
        (
            "warning",
            format!("{backend} 未激活，请确认是否由其他防火墙接管。"),
        )
    }
}

async fn ssh() -> Finding {
    let bin = std::env::var_os("ZAOOK_SSHD_BIN").unwrap_or_else(|| "sshd".into());
    let config =
        std::env::var_os("ZAOOK_SSHD_CONFIG").unwrap_or_else(|| "/etc/ssh/sshd_config".into());
    let out = output(Command::new(bin).args(["-T", "-f"]).arg(config), 64 * 1024).await;
    out.as_deref()
        .and_then(ssh_policy)
        .unwrap_or_else(|| unknown("无法核实 SSH 全局策略，请检查配置、服务端安装与读取权限。"))
}

fn ssh_policy(text: &str) -> Option<Finding> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    let (root, unrestricted) = match field("permitrootlogin ")? {
        "yes" => ("允许", true),
        "no" => ("禁止", false),
        "without-password" | "prohibit-password" => ("禁用口令", false),
        "forced-commands-only" => ("仅强制命令", false),
        _ => return None,
    };
    let switch = |name| match field(name)? {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    };
    let password = switch("passwordauthentication ")?;
    let empty = switch("permitemptypasswords ")?;
    let status = if empty || (unrestricted && password) {
        "critical"
    } else if password || unrestricted {
        "warning"
    } else {
        "ok"
    };
    let label = |flag| if flag { "允许" } else { "禁止" };
    Some((
        status,
        format!(
            "SSH 全局配置：root 登录{root}，口令认证{}，空口令{}。不含条件匹配，不代表当前会话或重载状态。",
            label(password),
            label(empty)
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_class_sizes_do_not_echo_diagnostic_or_partial_data() {
        let base = "Images|1.5GB\nContainers|0B\nLocal Volumes|42kB\n";
        let result = disk_sizes(base).unwrap();
        assert!(result.1.contains("1500.00"));
        assert!(result.1.contains("0.04"));
        assert!(disk_sizes("Images|5MB").is_none());
        assert!(disk_sizes(&format!("{base}Build Cache|1GB private")).is_none());
        assert!(disk_sizes(&format!("{base}Images|1GB")).is_none());
    }

    #[test]
    fn missing_ssh_fields_are_not_treated_as_safe_defaults() {
        let base = "permitrootlogin without-password\npasswordauthentication no\n";
        assert!(ssh_policy(base).is_none());
        let safe = format!("{base}permitemptypasswords no\nhostkey private\n");
        let result = ssh_policy(&safe).unwrap();
        assert_eq!(result.0, "ok");
        assert!(!result.1.contains("private"));
        assert_eq!(
            ssh_policy(&safe.replace("passwordauthentication no", "passwordauthentication yes"))
                .unwrap()
                .0,
            "warning"
        );
        assert_eq!(
            ssh_policy(&safe.replace("permitemptypasswords no", "permitemptypasswords yes"))
                .unwrap()
                .0,
            "critical"
        );
    }

    #[test]
    fn unavailable_firewall_is_not_a_stopped_firewall() {
        assert_eq!(firewall_state(firewall::Status::default()).0, "unknown");
        let stopped = firewall::Status {
            available: true,
            backend: firewall::Backend::Ufw,
            ..Default::default()
        };
        assert_eq!(firewall_state(stopped).0, "warning");
    }
}
