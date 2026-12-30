//! Agent 子进程隔离：环境变量清洗、资源上限与独立进程组。
//! 限制通过 setrlimit 在 fork/exec 前应用，不依赖 shell；`kill_child` 会终止整个进程组。

use tokio::process::Command;

const DEFAULT_MEMORY_MB: u64 = 4096;
const MAX_FSIZE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_NOFILE: u64 = 1024;
const MAX_NPROC: u64 = 256;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// 在启动前应用隔离。子进程继承的 `ZAOOK_*` 面板密钥、数据库连接与动态加载变量会被移除。
pub fn apply(cmd: &mut Command, timeout_secs: u64) {
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("ZAOOK_")
            || matches!(
                key.as_ref(),
                "DATABASE_URL" | "LD_PRELOAD" | "LD_AUDIT" | "BASH_ENV" | "ENV"
            )
        {
            cmd.env_remove(key.as_ref());
        }
    }
    // 不依赖调用方是否传入；禁止 Agent 修改或清理面板自身环境。
    for key in [
        "ZAOOK_MASTER_KEY",
        "ZAOOK_DATA_DIR",
        "ZAOOK_CONFIG",
        "DATABASE_URL",
        "LD_PRELOAD",
        "LD_AUDIT",
        "BASH_ENV",
        "ENV",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let memory_bytes =
            env_u64("ZAOOK_AGENT_MEMORY_MB", DEFAULT_MEMORY_MB).saturating_mul(1024 * 1024);
        let cpu_secs = timeout_secs.saturating_add(10).max(30);
        let std_cmd = cmd.as_std_mut();
        // SAFETY: 仅调用 async-signal-safe 的 setrlimit/setsid，不分配内存、不持有锁。
        unsafe {
            std_cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                let limits = [
                    (libc::RLIMIT_CPU, cpu_secs, cpu_secs.saturating_add(10)),
                    (libc::RLIMIT_AS, memory_bytes, memory_bytes),
                    (libc::RLIMIT_FSIZE, MAX_FSIZE_BYTES, MAX_FSIZE_BYTES),
                    (libc::RLIMIT_NOFILE, MAX_NOFILE, MAX_NOFILE),
                ];
                for (resource, soft, hard) in limits {
                    let rlim = libc::rlimit {
                        rlim_cur: soft as libc::rlim_t,
                        rlim_max: hard as libc::rlim_t,
                    };
                    if libc::setrlimit(resource, &rlim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                // 非 root 用户限制派生进程数；root 下该限制无效，忽略失败。
                let nproc = libc::rlimit {
                    rlim_cur: MAX_NPROC as libc::rlim_t,
                    rlim_max: MAX_NPROC as libc::rlim_t,
                };
                let _ = libc::setrlimit(libc::RLIMIT_NPROC, &nproc);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (cmd, timeout_secs);
}

/// 终止整个子进程组（setsid 后子进程为组长）。
pub fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid
        && pid <= i32::MAX as u32
    {
        // SAFETY: kill(-pid) 只作用于本模块以 setsid 启动的进程组。
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scrubs_panel_env_and_applies_limits() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("printf '%s|' \"${ZAOOK_MASTER_KEY:-unset}\" \"${DATABASE_URL:-unset}\"; ulimit -t; ulimit -v; ulimit -f")
            .env("ZAOOK_MASTER_KEY", "super-secret")
            .env("DATABASE_URL", "postgres://secret");
        apply(&mut cmd, 30);
        let out = cmd.output().await.unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("unset|unset|"), "{text}");
        assert!(!text.contains("super-secret") && !text.contains("postgres://"));
        let rest = text.trim_start_matches("unset|unset|");
        let limits: Vec<u64> = rest
            .split_whitespace()
            .map(|v| v.parse::<u64>().unwrap())
            .collect();
        assert!(limits[0] >= 30, "{text}");
        assert!(limits[1] >= 4096 * 1024, "{text}");
        assert!(limits[2] >= 512, "{text}");
    }
}
