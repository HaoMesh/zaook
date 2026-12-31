//! 托管应用运行时守护：为 node/python/go/other 站点生成启动脚本与 systemd 单元，
//! 并在站点保存、启停与删除时同步 systemd 状态。

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use axum::http::StatusCode;
use serde::Serialize;

use super::{AppError, Website, WebsitePaths, invalid, valid_name};
use crate::audit::sanitize_text;

const UNIT_MODE: u32 = 0o644;
const SCRIPT_MODE: u32 = 0o755;
const JOURNAL_MAX_BYTES: usize = 256 * 1024;
const JOURNAL_MAX_LINES: usize = 500;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AppStateItem {
    pub id: i64,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AppLogs {
    pub unit: String,
    pub lines: Vec<String>,
}

pub(super) fn is_runtime_kind(kind: &str) -> bool {
    matches!(kind, "node" | "python" | "go" | "other")
}

pub(super) fn unit_name(name: &str) -> String {
    format!("zaook-app-{name}.service")
}

pub(super) fn script_name(name: &str) -> String {
    format!("zaook-app-{name}.sh")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Escape a path for systemd unit directives: `%` must be doubled, and
/// backslashes/quotes are escaped inside the surrounding double quotes.
fn systemd_escape(value: &str) -> String {
    value
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// Path-valued systemd directives (such as `WorkingDirectory`) do not support
/// quoting; quotes become part of the path and fail unit verification.
fn systemd_path_escape(value: &str) -> String {
    value.replace('%', "%%")
}

pub(super) fn render_script(site: &Website) -> String {
    let app = &site.settings.app;
    let mut out = String::new();
    out.push_str("#!/bin/sh\n");
    out.push_str(&format!(
        "# Managed by zaook website module: {}\n",
        site.name
    ));
    out.push_str(&format!("cd {} || exit 1\n", shell_quote(&site.root_dir)));
    out.push_str(&format!("export PORT='{}'\n", app.port));
    out.push_str(&format!("export ZAOOK_SITE={}\n", shell_quote(&site.name)));
    out.push_str(&format!(
        "export ZAOOK_RUNTIME={}\n",
        shell_quote(&app.runtime)
    ));
    for raw in app.env.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            out.push_str(&format!("export {}={}\n", key, shell_quote(value)));
        }
    }
    out.push_str(&app.command);
    out.push('\n');
    out
}

pub(super) fn render_unit(paths: &WebsitePaths, site: &Website) -> String {
    let script = paths.app_unit_dir.join(script_name(&site.name));
    let restart = if site.settings.app.auto_restart {
        "on-failure"
    } else {
        "no"
    };
    format!(
        "# Managed by zaook website module.\n\
[Unit]\n\
Description=zaook application: {name}\n\
After=network-online.target\n\
Wants=network-online.target\n\n\
[Service]\n\
Type=simple\n\
WorkingDirectory={root}\n\
ExecStart=/bin/sh \"{script}\"\n\
Restart={restart}\n\
RestartSec=3\n\
KillMode=mixed\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        name = site.name,
        root = systemd_path_escape(&site.root_dir),
        script = systemd_escape(&script.to_string_lossy()),
    )
}

fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), AppError> {
    let dir = path.parent().ok_or_else(|| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "app_unit_failed",
            "应用单元路径无效",
        )
    })?;
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("zaook-tmp");
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    file.write_all(bytes)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    drop(file);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

fn unlink(path: &Path) -> Result<(), AppError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct UnitSnapshot {
    script: PathBuf,
    script_bytes: Option<Vec<u8>>,
    unit: PathBuf,
    unit_bytes: Option<Vec<u8>>,
}

impl UnitSnapshot {
    fn capture(paths: &WebsitePaths, name: &str) -> Result<Self, AppError> {
        let script = paths.app_unit_dir.join(script_name(name));
        let unit = paths.app_unit_dir.join(unit_name(name));
        Ok(Self {
            script_bytes: read_optional(&script)?,
            script,
            unit_bytes: read_optional(&unit)?,
            unit,
        })
    }

    fn restore(&self) -> Result<(), AppError> {
        match &self.script_bytes {
            Some(bytes) => write_atomic(&self.script, bytes, SCRIPT_MODE)?,
            None => unlink(&self.script)?,
        }
        match &self.unit_bytes {
            Some(bytes) => write_atomic(&self.unit, bytes, UNIT_MODE)?,
            None => unlink(&self.unit)?,
        }
        Ok(())
    }
}

fn run_tool(bin: &Path, args: &[&str]) -> std::io::Result<(i32, String, String)> {
    let output = Command::new(bin).args(args).output()?;
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

fn tool_output(stdout: &str, stderr: &str) -> String {
    let text = [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let cleaned = sanitize_text(text);
    if cleaned.len() > 2048 {
        cleaned[..2048].to_string()
    } else {
        cleaned
    }
}

fn unit_error(action: &str, detail: impl Into<String>) -> AppError {
    AppError::api(
        StatusCode::BAD_REQUEST,
        "app_unit_failed",
        format!("{action}：{}", sanitize_text(&detail.into())),
    )
}

/// Write script + unit and apply them via systemctl; roll back on any failure.
pub(super) fn apply_unit(paths: &WebsitePaths, site: &Website) -> Result<(), AppError> {
    if !valid_name(&site.name) {
        return Err(invalid("website_invalid_name", "非法站点名称"));
    }
    let name = site.name.as_str();
    let unit = unit_name(name);
    let snap = UnitSnapshot::capture(paths, name)?;
    let result = (|| -> Result<(), String> {
        write_atomic(
            &paths.app_unit_dir.join(script_name(name)),
            render_script(site).as_bytes(),
            SCRIPT_MODE,
        )
        .map_err(|e| e.to_string())?;
        write_atomic(
            &paths.app_unit_dir.join(&unit),
            render_unit(paths, site).as_bytes(),
            UNIT_MODE,
        )
        .map_err(|e| e.to_string())?;
        for args in [
            vec!["daemon-reload"],
            vec!["enable", unit.as_str()],
            vec!["restart", unit.as_str()],
        ] {
            match run_tool(&paths.systemctl_bin, &args) {
                Ok((0, _, _)) => {}
                Ok((_, stdout, stderr)) => return Err(tool_output(&stdout, &stderr)),
                Err(err) => return Err(err.to_string()),
            }
        }
        Ok(())
    })();
    if let Err(detail) = result {
        let restored = snap.restore();
        let _ = run_tool(&paths.systemctl_bin, &["daemon-reload"]);
        if snap.unit_bytes.is_some() {
            let _ = run_tool(&paths.systemctl_bin, &["restart", &unit]);
        }
        return Err(match restored {
            Ok(()) => unit_error("应用应用单元失败", detail),
            Err(err) => unit_error(
                "应用应用单元失败",
                format!("{detail}；恢复旧单元失败：{err}"),
            ),
        });
    }
    Ok(())
}

/// Disable and delete an application unit, then reload systemd.
pub(super) fn remove_unit(paths: &WebsitePaths, name: &str) -> Result<(), AppError> {
    if !valid_name(name) {
        return Err(invalid("website_invalid_name", "非法站点名称"));
    }
    let unit = unit_name(name);
    let script = paths.app_unit_dir.join(script_name(name));
    let unit_path = paths.app_unit_dir.join(&unit);
    if !script.exists() && !unit_path.exists() {
        return Ok(());
    }
    let (code, stdout, stderr) = run_tool(&paths.systemctl_bin, &["disable", "--now", &unit])
        .map_err(|e| unit_error("移除应用单元失败", e.to_string()))?;
    if code != 0 {
        return Err(unit_error(
            "移除应用单元失败",
            tool_output(&stdout, &stderr),
        ));
    }
    unlink(&unit_path)?;
    unlink(&script)?;
    let (code, stdout, stderr) = run_tool(&paths.systemctl_bin, &["daemon-reload"])
        .map_err(|e| unit_error("移除应用单元失败", e.to_string()))?;
    if code != 0 {
        return Err(unit_error(
            "移除应用单元失败",
            tool_output(&stdout, &stderr),
        ));
    }
    Ok(())
}

pub(super) fn control(paths: &WebsitePaths, site: &Website, action: &str) -> Result<(), AppError> {
    let unit = unit_name(&site.name);
    let (code, stdout, stderr) = run_tool(&paths.systemctl_bin, &[action, &unit]).map_err(|e| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "app_control_failed",
            format!("无法执行 systemctl：{}", sanitize_text(&e.to_string())),
        )
    })?;
    if code != 0 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "app_control_failed",
            format!("{action} 应用失败：{}", tool_output(&stdout, &stderr)),
        ));
    }
    Ok(())
}

const ACTIVE_STATES: [&str; 8] = [
    "active",
    "inactive",
    "failed",
    "activating",
    "deactivating",
    "reloading",
    "unknown",
    "unavailable",
];

/// Query all application units with a single `systemctl is-active -- ...` call.
pub(super) fn status_all(paths: &WebsitePaths, names: &[(i64, String)]) -> Vec<AppStateItem> {
    if names.is_empty() {
        return Vec::new();
    }
    let units: Vec<String> = names.iter().map(|(_, name)| unit_name(name)).collect();
    let mut args = Vec::with_capacity(units.len() + 2);
    args.push("is-active");
    args.push("--");
    args.extend(units.iter().map(String::as_str));
    let stdout = match run_tool(&paths.systemctl_bin, &args) {
        Ok((0 | 3, stdout, _)) => stdout,
        _ => {
            return names
                .iter()
                .map(|(id, _)| AppStateItem {
                    id: *id,
                    state: "unavailable".into(),
                })
                .collect();
        }
    };
    let mut states = stdout
        .lines()
        .map(|line| {
            let state = line.trim();
            if ACTIVE_STATES.contains(&state) {
                state.to_string()
            } else {
                "unknown".into()
            }
        })
        .collect::<Vec<_>>();
    states.resize(names.len(), "unknown".into());
    names
        .iter()
        .zip(states)
        .map(|((id, _), state)| AppStateItem { id: *id, state })
        .collect()
}

pub(super) fn journal(paths: &WebsitePaths, name: &str, lines: usize) -> Result<AppLogs, AppError> {
    let lines = lines.clamp(1, 500).to_string();
    let unit = unit_name(name);
    let (code, stdout, stderr) = run_tool(
        &paths.journalctl_bin,
        &["-u", &unit, "-n", &lines, "--no-pager", "-o", "short-iso"],
    )
    .map_err(|e| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "app_logs_failed",
            format!("无法读取应用日志：{}", sanitize_text(&e.to_string())),
        )
    })?;
    if code != 0 {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "app_logs_failed",
            format!("读取应用日志失败：{}", tool_output(&stdout, &stderr)),
        ));
    }
    let start = stdout.len().saturating_sub(JOURNAL_MAX_BYTES);
    let bytes = if start > 0 {
        let tail = &stdout.as_bytes()[start..];
        match tail.iter().position(|b| *b == b'\n') {
            Some(pos) => &tail[pos + 1..],
            None => tail,
        }
    } else {
        stdout.as_bytes()
    };
    let text = String::from_utf8_lossy(bytes);
    let mut kept: Vec<String> = text
        .lines()
        .rev()
        .take(JOURNAL_MAX_LINES)
        .map(str::to_owned)
        .collect();
    kept.reverse();
    Ok(AppLogs { unit, lines: kept })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::website::{
        Settings, WebsiteInput,
        tests::{paths, temp_dir},
        validate_input,
    };

    fn runtime_input(dir: &Path, name: &str, port: u16) -> WebsiteInput {
        WebsiteInput {
            settings: Some(Settings {
                php_fpm: "unix:/run/php/php8.3-fpm.sock".into(),
                app: super::super::rules::App {
                    runtime: "/usr/bin/node".into(),
                    command: "exec node dist/server.js $PORT".into(),
                    port,
                    env: "NODE_ENV='prod'\nAUTH=a=b\n_EMPTY=".into(),
                    auto_restart: true,
                },
                ..Default::default()
            }),
            name: name.into(),
            domains: vec!["app.example".into()],
            kind: "node".into(),
            root_dir: dir.join("www").to_string_lossy().into_owned(),
            listen_port: 80,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn renders_script_and_unit_with_escaping() {
        let dir = temp_dir("app-render");
        let mut site = validate_input(&runtime_input(&dir, "app", 3000)).unwrap();
        site.root_dir = format!("{}/www/100% 'quoted'", dir.display());
        assert_eq!(site.settings.php_fpm, "");
        let script = render_script(&site);
        assert!(script.starts_with("#!/bin/sh\n# Managed by zaook website module: app\n"));
        assert!(script.contains("cd '/tmp/"));
        assert!(script.contains("export PORT='3000'\n"));
        assert!(script.contains("export ZAOOK_SITE='app'\n"));
        assert!(script.contains("export ZAOOK_RUNTIME='/usr/bin/node'\n"));
        assert!(script.contains("export NODE_ENV=''\\''prod'\\'''\n"));
        assert!(script.contains("export AUTH='a=b'\n"));
        assert!(script.contains("export _EMPTY=''\n"));
        assert!(
            script
                .trim_end()
                .ends_with("exec node dist/server.js $PORT")
        );

        let p = paths(&dir, 0, 0);
        let unit = render_unit(&p, &site);
        assert!(unit.contains("Description=zaook application: app\n"));
        assert!(unit.contains("WorkingDirectory=/tmp/"));
        assert!(!unit.contains("WorkingDirectory=\""));
        assert!(unit.contains("100%%"));
        assert!(unit.contains("ExecStart=/bin/sh \""));
        assert!(unit.contains("zaook-app-app.sh\""));
        assert!(unit.contains("Restart=on-failure\n"));
        site.settings.app.auto_restart = false;
        assert!(render_unit(&p, &site).contains("Restart=no\n"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn apply_control_status_journal_and_rollback_with_fake_systemctl() {
        let dir = temp_dir("app-ctl");
        let p = paths(&dir, 0, 0);
        let site = validate_input(&runtime_input(&dir, "demo", 3100)).unwrap();
        apply_unit(&p, &site).unwrap();
        let script = p.app_unit_dir.join(script_name("demo"));
        let unit = p.app_unit_dir.join(unit_name("demo"));
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(&unit).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let log = fs::read_to_string(dir.join("systemctl.log")).unwrap();
        assert!(log.contains("daemon-reload"));
        assert!(log.contains("enable zaook-app-demo.service"));
        assert!(log.contains("restart zaook-app-demo.service"));

        control(&p, &site, "start").unwrap();
        assert!(
            fs::read_to_string(dir.join("systemctl.log"))
                .unwrap()
                .contains("start zaook-app-demo.service")
        );

        fs::write(
            dir.join("systemctl.out"),
            "active\ninactive\nfailed\nactivating\n",
        )
        .unwrap();
        let states = status_all(
            &p,
            &[
                (1, "demo".into()),
                (2, "b".into()),
                (3, "c".into()),
                (4, "d".into()),
                (5, "e".into()),
            ],
        );
        assert_eq!(
            states[0],
            AppStateItem {
                id: 1,
                state: "active".into()
            }
        );
        assert_eq!(states[1].state, "inactive");
        assert_eq!(states[2].state, "failed");
        assert_eq!(states[3].state, "activating");
        assert_eq!(states[4].state, "unknown");
        fs::remove_file(dir.join("systemctl.out")).unwrap();

        fs::write(dir.join("journalctl.out"), "line1\nline2\n").unwrap();
        let logs = journal(&p, "demo", 2000).unwrap();
        assert_eq!(logs.unit, "zaook-app-demo.service");
        assert_eq!(logs.lines, ["line1", "line2"]);
        assert!(
            fs::read_to_string(dir.join("journalctl.log"))
                .unwrap()
                .contains("-u zaook-app-demo.service -n 500 --no-pager -o short-iso")
        );

        // systemctl 失败时旧 unit 恢复且返回 app_unit_failed。
        let old_unit = fs::read(&unit).unwrap();
        fs::write(dir.join("systemctl.rc"), "1\n").unwrap();
        fs::write(dir.join("systemctl.out"), "permission denied\n").unwrap();
        let mut broken = site.clone();
        broken.settings.app.command = "exec node broken.js".into();
        let err = apply_unit(&p, &broken).unwrap_err();
        assert_eq!(err.code(), "app_unit_failed");
        assert!(err.public_message().contains("permission denied"));
        assert_eq!(fs::read(&unit).unwrap(), old_unit);
        assert!(render_script(&site) == fs::read_to_string(&script).unwrap());

        let err = control(&p, &site, "restart").unwrap_err();
        assert_eq!(err.code(), "app_control_failed");
        fs::write(dir.join("journalctl.rc"), "1\n").unwrap();
        let err = journal(&p, "demo", 10).unwrap_err();
        assert_eq!(err.code(), "app_logs_failed");

        fs::remove_file(dir.join("systemctl.rc")).unwrap();
        fs::remove_file(dir.join("systemctl.out")).unwrap();
        fs::remove_file(dir.join("journalctl.rc")).unwrap();
        remove_unit(&p, "demo").unwrap();
        assert!(!unit.exists());
        assert!(!script.exists());
        assert!(
            fs::read_to_string(dir.join("systemctl.log"))
                .unwrap()
                .contains("disable --now zaook-app-demo.service")
        );
        // 文件不存在时不调用 systemctl。
        let before = fs::read_to_string(dir.join("systemctl.log")).unwrap().len();
        remove_unit(&p, "demo").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("systemctl.log")).unwrap().len(),
            before
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn status_all_reports_unavailable_when_binary_missing() {
        let dir = temp_dir("app-unavailable");
        let mut p = paths(&dir, 0, 0);
        p.systemctl_bin = dir.join("missing-systemctl");
        let states = status_all(&p, &[(7, "demo".into())]);
        assert_eq!(
            states,
            [AppStateItem {
                id: 7,
                state: "unavailable".into()
            }]
        );
        assert!(status_all(&p, &[]).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
