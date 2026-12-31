//! Deliberately separate from Agent worktree launches. Administrators provision one
//! standalone Linux executable and a provider-only egress namespace per CLI. No PATH
//! discovery, version probes, login prompts, shared homes, shell or project mounts.
use std::{
    env,
    ffi::CString,
    fs::{self, File},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    process::Stdio,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use super::{INSTRUCTION, MAX_RESPONSE, failed, summary, unavailable, valid_key};
use crate::agents::adapter::{extract_text, parse_json_line};
use crate::error::AppError;

const BWRAP: &str = "/usr/bin/bwrap";
const CA: &str = "/etc/ssl/certs/ca-certificates.crt";
const DNS: &str = "/etc/netns/zaook-bot-{kind}/resolv.conf";
const KEY_DIR: &str = "/etc/zaook/bot-keys";

struct Provider {
    name: &'static str,
    key_env: &'static str,
    argv: &'static [&'static str],
}

fn provider(kind: &str) -> Option<Provider> {
    Some(match kind {
        "omp" => Provider {
            name: "omp",
            key_env: "OPENAI_API_KEY",
            argv: &["-p", "--mode=json", "--no-tools", "--no-session"],
        },
        "agy" => Provider {
            name: "agy",
            key_env: "GEMINI_API_KEY",
            argv: &["-p", "--output-format", "stream-json"],
        },
        "codex" => Provider {
            name: "codex",
            key_env: "CODEX_API_KEY",
            argv: &[
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--json",
                "--sandbox",
                "read-only",
                "--disable",
                "shell_tool",
                "-",
            ],
        },
        _ => return None,
    })
}

// Avoid symlinks, replacement via writable ancestors and setuid/setgid launchers.
fn trusted(path: &str, access: u32) -> bool {
    let path = Path::new(path);
    path.ancestors().all(|entry| {
        fs::symlink_metadata(entry).is_ok_and(|meta| {
            meta.uid() == 0
                && meta.mode() & 0o022 == 0
                && if entry == path {
                    meta.is_file() && meta.mode() & 0o6000 == 0 && meta.mode() & access == access
                } else {
                    meta.is_dir() && meta.mode() & 1 != 0
                }
        })
    })
}

fn host_key_path(kind: &str) -> String {
    format!("{KEY_DIR}/{kind}.key")
}

/// Raw-syscall key reader for `pre_exec`. `buf` must have room for the maximum
/// 4096-byte key plus one trailing NUL byte; no allocation occurs after fork.
fn read_host_key(path: *const libc::c_char, buf: &mut [u8; 4097]) -> Result<usize, std::io::Error> {
    // SAFETY: `path` is a NUL-terminated CString owned by the pre_exec closure,
    // and the stack buffer outlives this call.
    unsafe {
        let fd = libc::open(path, libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let len = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
        let close = libc::close(fd);
        if len <= 0 || len as usize >= buf.len() || close != 0 {
            return Err(std::io::Error::other("invalid provider key file"));
        }
        let key = std::str::from_utf8(&buf[..len as usize])
            .ok()
            .filter(|key| valid_key(key))
            .ok_or_else(|| std::io::Error::other("invalid provider key file"))?;
        Ok(key.len())
    }
}

fn network(name: &str) -> Option<File> {
    let path = format!("/run/netns/zaook-bot-{name}");
    if !trusted(&path, 0) {
        return None;
    }
    let net = File::open(path).ok()?;
    let ns = net.metadata().ok()?;
    for path in ["/proc/self/ns/net", "/proc/1/ns/net"] {
        let host = fs::metadata(path).ok()?;
        if (host.dev(), host.ino()) == (ns.dev(), ns.ino()) {
            return None;
        }
    }
    // SAFETY: Linux NS_GET_NSTYPE takes no argument and only queries the open fd.
    let kind = unsafe { libc::ioctl(net.as_raw_fd(), libc::NS_GET_NSTYPE) };
    (kind == libc::CLONE_NEWNET).then_some(net)
}

pub(super) struct Runner {
    provider: Provider,
    binary: String,
    dns: String,
    key_file: String,
    net: File,
    key: String,
}

impl Runner {
    pub(super) fn load(kind: &str, user_id: i64) -> Option<Self> {
        let provider = provider(kind)?;
        let owner = env::var("ZAOOK_BOT_CLI_USER_ID")
            .ok()?
            .parse::<i64>()
            .ok()?;
        // SAFETY: geteuid has no arguments or side effects.
        if owner <= 0 || owner != user_id || unsafe { libc::geteuid() } != 0 {
            return None;
        }
        let key = env::var(format!("ZAOOK_BOT_{}_API_KEY", kind.to_ascii_uppercase())).ok()?;
        let binary = format!("/usr/local/lib/zaook/bot/{kind}");
        let dns = DNS.replace("{kind}", kind);
        let key_file = host_key_path(kind);
        if !valid_key(&key)
            || !trusted(BWRAP, 5)
            || !trusted(&binary, 5)
            || !trusted(CA, 4)
            || !trusted(&dns, 4)
            || !trusted(&key_file, 4)
            || fs::read(&key_file).ok().as_deref() != Some(key.as_bytes())
            || unsafe { libc::geteuid() } != 0
            || unsafe { libc::getegid() } != 65534
        {
            return None;
        }
        Some(Self {
            provider,
            binary,
            dns,
            key_file,
            net: network(kind)?,
            key,
        })
    }

    pub(super) async fn run(self, prompt: &str) -> Result<String, AppError> {
        if prompt.contains(&self.key) {
            return Err(unavailable());
        }
        let mut cmd = Command::new(BWRAP);
        cmd.env_clear()
            .env("HOME", "/tmp/home")
            .env("PATH", "/nonexistent")
            .env(self.provider.key_env, self.key.as_str())
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .args([
                "--die-with-parent",
                "--unshare-user",
                "--disable-userns",
                "--unshare-pid",
                "--unshare-uts",
                "--unshare-ipc",
                "--cap-drop",
                "ALL",
                "--dev",
                "/dev",
                "--ro-bind",
                CA,
                "/etc/ssl/certs/ca-certificates.crt",
                "--ro-bind",
                &self.dns,
                "/etc/resolv.conf",
                "--ro-bind",
                &self.binary,
                "/engine",
                "--ro-bind",
                &self.key_file,
                "/key",
                "--size",
                "33554432",
                "--tmpfs",
                "/tmp",
                "--dir",
                "/tmp/home",
                "--dir",
                "/tmp/work",
                "--chdir",
                "/tmp/work",
                "--remount-ro",
                "/",
                "--",
                "/engine",
            ])
            .args(self.provider.argv);
        // Never use the server's network. setns pins the checked namespace even if the
        // administrator later rebinds its name. The namespace firewall must allow only
        // the intended provider. No privilege fallback if any sandbox operation fails.
        let net = self.net;
        let key_env = CString::new(self.provider.key_env).map_err(|_| unavailable())?;
        // bwrap mounts `--ro-bind <key_file> /key` only after this hook runs; the
        // validated host file is the only source for the provider credential env.
        let key_path = CString::new(self.key_file.as_str()).map_err(|_| unavailable())?;
        // SAFETY: after fork only raw syscalls and errno retrieval are used. The captured
        // file stays open through setns and closes on exec. Drop all host groups and IDs.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setns(net.as_raw_fd(), libc::CLONE_NEWNET) != 0
                    || libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setgid(65534) != 0
                    || libc::setuid(65534) != 0
                    || libc::unsetenv(key_env.as_ptr()) != 0
                    || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                let limits = [
                    (libc::RLIMIT_CPU, 30, 40),
                    (
                        libc::RLIMIT_AS,
                        2 * 1024 * 1024 * 1024,
                        2 * 1024 * 1024 * 1024,
                    ),
                    (libc::RLIMIT_FSIZE, 8 * 1024 * 1024, 8 * 1024 * 1024),
                    (libc::RLIMIT_NOFILE, 1024, 1024),
                ];
                for (resource, soft, hard) in limits {
                    let rlim = libc::rlimit {
                        rlim_cur: soft,
                        rlim_max: hard,
                    };
                    if libc::setrlimit(resource, &rlim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                let mut buf = [0u8; 4097];
                let len = read_host_key(key_path.as_ptr(), &mut buf)?;
                buf[len] = 0;
                if libc::setenv(key_env.as_ptr(), buf.as_ptr().cast(), 1) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // bwrap's private PID namespace dies with its supervisor on cancellation,
        // including descendants that changed process groups. Nothing is persisted.
        let mut child = cmd.spawn().map_err(|_| unavailable())?;
        let mut stdin = child.stdin.take().ok_or_else(failed)?;
        let stdout = child.stdout.take().ok_or_else(failed)?;
        let send = async move {
            for part in [INSTRUCTION, "\n\n", prompt, "\n"] {
                stdin
                    .write_all(part.as_bytes())
                    .await
                    .map_err(|_| failed())?;
            }
            Ok(())
        };
        let receive = async move {
            let mut output = Vec::new();
            stdout
                .take(MAX_RESPONSE + 1)
                .read_to_end(&mut output)
                .await
                .map_err(|_| failed())?;
            if output.len() as u64 > MAX_RESPONSE {
                return Err(failed());
            }
            Ok(output)
        };
        let (_, output) = tokio::try_join!(send, receive)?;
        if !child.wait().await.map_err(|_| failed())?.success() {
            return Err(failed());
        }
        parse(
            self.provider.name,
            std::str::from_utf8(&output).map_err(|_| failed())?,
            &self.key,
        )
    }
}

// The workbench also displays progress, diagnostics and tool output. Select strictly
// assistant text here before reusing its stream-json helpers.
fn parse(kind: &str, output: &str, key: &str) -> Result<String, AppError> {
    let mut text = None;
    let mut completed = false;
    for event in output.lines().filter_map(parse_json_line) {
        let ty = event["type"].as_str().unwrap_or_default();
        let message = &event["message"];
        if ty.contains("tool")
            || matches!(ty, "error" | "turn.failed")
            || !event["error"].is_null()
            || event["is_error"] == true
            || !event["errorMessage"].is_null()
            || !message["errorMessage"].is_null()
            || message["stopReason"] == "error"
        {
            return Err(failed());
        }
        match (kind, ty) {
            ("codex", "item.completed") => match event["item"]["type"].as_str() {
                Some("agent_message") if event["item"]["phase"] != "commentary" => {
                    text = event["item"]["text"].as_str().map(str::to_owned);
                    completed = false;
                }
                Some("agent_message" | "reasoning") => {}
                _ => return Err(failed()),
            },
            ("codex", "turn.completed") => completed = true,
            ("agy", "result") => {
                if let Some(result) = event["result"].as_str() {
                    text = Some(result.to_owned());
                }
            }
            ("omp", "message_end") if message["role"] != "assistant" => continue,
            ("omp", "message_end") | ("agy", "assistant") => {
                if message["content"].as_array().is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|part| !matches!(part["type"].as_str(), Some("text" | "thinking")))
                }) {
                    return Err(failed());
                }
                text = extract_text(message);
            }
            _ => {}
        }
    }
    if kind == "codex" && !completed {
        return Err(failed());
    }
    summary(text.as_deref().ok_or_else(failed)?, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_exec_reads_validated_host_key_file_not_sandbox_mount() {
        for kind in ["omp", "agy", "codex"] {
            let path = host_key_path(kind);
            assert_eq!(path, format!("/etc/zaook/bot-keys/{kind}.key"));
            assert_ne!(path, "/key");
        }

        let dir = std::env::temp_dir().join(format!("zaook-cli-key-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("provider.key");
        let key = "provider-secret-key";
        fs::write(&file, key).unwrap();
        let path = CString::new(file.to_str().unwrap()).unwrap();
        let mut buf = [0u8; 4097];
        let len = read_host_key(path.as_ptr(), &mut buf).unwrap();
        buf[len] = 0;
        assert_eq!(&buf[..len], key.as_bytes());
        assert!(valid_key(std::str::from_utf8(&buf[..len]).unwrap()));

        for invalid in ["", "a\nb", "a\0b", &"k".repeat(4097)] {
            fs::write(&file, invalid).unwrap();
            assert!(
                read_host_key(path.as_ptr(), &mut buf).is_err(),
                "{invalid:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_progress_and_diagnostics_cannot_become_summaries() {
        let codex = r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"progress"}}
{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#;
        assert!(parse("codex", codex, "secret").is_err());
        let done = format!("{codex}\n{{\"type\":\"turn.completed\"}}");
        assert_eq!(parse("codex", &done, "secret").unwrap(), "ok");
        let omp = r#"{"type":"message_end","message":{"role":"user","content":"secret"}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"ok"}]}}"#;
        assert_eq!(parse("omp", omp, "secret").unwrap(), "ok");
        let agy = r#"{"type":"result","result":"ok"}"#;
        assert_eq!(parse("agy", agy, "secret").unwrap(), "ok");
        for line in [
            r#"{"type":"result","is_error":true,"result":"diagnostics"}"#,
            r#"{"type":"tool_use","text":"do something"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#,
        ] {
            assert!(parse("agy", &format!("{agy}\n{line}"), "secret").is_err());
        }
    }
}
