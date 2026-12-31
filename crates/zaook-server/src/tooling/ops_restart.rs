//! 仅处理已逐次审批的 systemd 服务。探测地址、配置检查器及参数均不可由 Bot 指定。

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::Ipv4Addr,
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::{sleep, timeout},
};

use super::{Access, AppError, AppState, ToolOutcome, Value, outcome};
use crate::{ops, resource_scope};

type Check<T> = Result<T, &'static str>;

pub(super) fn valid_service(unit: &str) -> bool {
    ops::valid_unit_name(unit)
        && unit
            .strip_suffix(".service")
            .is_some_and(|name| !name.is_empty() && !name.starts_with('@') && !name.ends_with('@'))
}

pub(super) async fn authorize<'a>(access: &Access, params: &'a Value) -> Result<&'a str, AppError> {
    let unit = params
        .get("unit")
        .and_then(Value::as_str)
        .filter(|name| valid_service(name))
        .ok_or_else(|| AppError::Validation("服务单元名不合法".into()))?;
    resource_scope::check_resource_access(
        &access.state.db,
        access.user_id,
        &access.role,
        "service",
        unit,
        "manage",
    )
    .await?;
    Ok(unit)
}

// 不读取 ExecStart、环境变量、服务描述或日志。调用方限制整个阶段的耗时。
async fn show(units: &[&str], properties: &str) -> Check<String> {
    const LIMIT: u64 = 64 * 1024;
    let mut child = Command::new("systemctl")
        .args([
            "show",
            "--no-pager",
            "--all",
            "--property",
            properties,
            "--",
        ])
        .args(units)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "无法启动 systemctl")?;
    let mut text = String::new();
    child
        .stdout
        .take()
        .ok_or("无法读取 systemd 属性")?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .await
        .map_err(|_| "无法读取 systemd 属性")?;
    if text.len() as u64 > LIMIT {
        return Err("systemd 属性超过复核上限");
    }
    if !child.wait().await.is_ok_and(|status| status.success()) {
        return Err("systemd 不可用或无法查询单元");
    }
    Ok(text)
}

fn property<'a>(text: &'a str, key: &str) -> Check<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .ok_or("systemd 未提供必要的单元属性")
}

fn loaded(text: &str, unit: &str) -> Check<()> {
    if property(text, "LoadState")? != "loaded" || property(text, "Id")? != unit {
        return Err("服务未加载或不是指定的规范单元，请检查名称、别名与授权范围");
    }
    if property(text, "NeedDaemonReload")? != "no" {
        return Err("单元配置已变更，须先由管理员检查并重新加载 systemd 配置");
    }
    Ok(())
}

fn dependencies(text: &str) -> Check<Vec<&str>> {
    let mut units = Vec::new();
    for key in ["Requires", "Requisite", "BindsTo"] {
        for unit in property(text, key)?.split_ascii_whitespace() {
            // systemd 根挂载单元是 -.mount，所有单元名均位于 -- 之后。
            if unit.len() > 255 || unit.contains(['*', '?', '[', ']']) {
                return Err("强依赖名称无法安全解析");
            }
            if !units.contains(&unit) {
                if units.len() == 64 {
                    return Err("直接强依赖超过 64 个，须人工核实");
                }
                units.push(unit);
            }
        }
    }
    Ok(units)
}

fn dependencies_ready(mut remaining: Vec<&str>, reply: &str) -> Check<()> {
    // 不回显依赖名称或状态，避免跨出目标服务的授权范围。
    for record in reply.trim().split("\n\n") {
        let id = property(record, "Id")?;
        let index = remaining
            .iter()
            .position(|&unit| unit == id)
            .ok_or("强依赖结果与请求不符")?;
        remaining.swap_remove(index);
        if property(record, "LoadState")? != "loaded"
            || property(record, "ActiveState")? != "active"
        {
            return Err("存在未加载或未活跃的直接强依赖，须人工核实");
        }
    }
    if !remaining.is_empty() {
        return Err("未能复核全部直接强依赖");
    }
    Ok(())
}

async fn config_test(unit: &str) -> Check<&'static str> {
    let mut cmd = match unit {
        "nginx.service" => Command::new(crate::website::WebsitePaths::from_env().nginx_bin),
        "ssh.service" | "sshd.service" => Command::new(
            std::env::var_os("ZAOOK_SSHD_BIN").unwrap_or_else(|| "/usr/sbin/sshd".into()),
        ),
        "apache2.service" => Command::new("apache2ctl"),
        "httpd.service" => Command::new("httpd"),
        _ => {
            return Ok("配置预检仅覆盖 systemd 已加载状态与重载标记；无专用检查器，未验证业务配置");
        }
    };
    cmd.arg("-t");
    if matches!(unit, "ssh.service" | "sshd.service") {
        cmd.arg("-f").arg(
            std::env::var_os("ZAOOK_SSHD_CONFIG").unwrap_or_else(|| "/etc/ssh/sshd_config".into()),
        );
    }
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|_| "无法运行专用配置检查器，须人工核实")?;
    if !status.success() {
        return Err("服务配置语法预检未通过，请检查本机配置与面板权限");
    }
    Ok("专用语法检查通过（默认或面板配置，不覆盖自定义启动参数）")
}

async fn preflight(unit: &str, evidence: &mut Vec<String>) -> Check<String> {
    let text = show(&[unit], "Id,LoadState,ActiveState,CanStart,CanStop,NeedDaemonReload,InvocationID,Requires,Requisite,BindsTo").await?;
    loaded(&text, unit)?;
    if property(&text, "CanStart")? != "yes" || property(&text, "CanStop")? != "yes" {
        return Err("单元不允许启动或停止");
    }
    let active = property(&text, "ActiveState")?;
    if !matches!(active, "active" | "inactive" | "failed") {
        return Err("服务正在切换状态，暂不执行重启");
    }
    evidence.push(format!("重启前：{active}，单元配置已加载且无待重载标记"));
    let deps = dependencies(&text)?;
    if !deps.is_empty() {
        let reply = show(&deps, "Id,LoadState,ActiveState").await?;
        dependencies_ready(deps, &reply)?;
    }
    evidence.push("未发现未就绪的直接强依赖（Requires、Requisite、BindsTo）".into());
    evidence.push(config_test(unit).await?.into());
    let invocation = property(&text, "InvocationID")?;
    if active == "active" && invocation.is_empty() {
        return Err("无法确定当前服务运行批次");
    }
    Ok(invocation.into())
}

fn verified_pid(text: &str, unit: &str, before: &str) -> Check<Option<u32>> {
    loaded(text, unit)?;
    if property(text, "ActiveState")? != "active" || property(text, "Result")? != "success" {
        return Err("服务未达到 active 或运行结果异常");
    }
    let invocation = property(text, "InvocationID")?;
    if invocation.is_empty() || invocation == before {
        return Err("未确认服务已切换到新的运行批次");
    }
    let sub = property(text, "SubState")?;
    if property(text, "Type")? == "oneshot"
        && sub == "exited"
        && property(text, "RemainAfterExit")? == "yes"
    {
        return Ok(None);
    }
    let pid = property(text, "MainPID")?
        .parse::<u32>()
        .map_err(|_| "无法识别服务主进程")?;
    if sub != "running" || pid <= 1 {
        return Err("服务没有处于运行状态的主进程");
    }
    Ok(Some(pid))
}

fn default_port(unit: &str) -> Option<u16> {
    match unit {
        "nginx.service" | "apache2.service" | "httpd.service" | "caddy.service" => Some(80),
        "ssh.service" | "sshd.service" => Some(22),
        "mysql.service" | "mysqld.service" | "mariadb.service" => Some(3306),
        "postgresql.service" | "postgres.service" => Some(5432),
        "redis.service" | "redis-server.service" => Some(6379),
        "memcached.service" => Some(11211),
        _ => None,
    }
}

fn live_process(stat: &str) -> bool {
    stat.rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_ascii_whitespace().next())
        .is_some_and(|state| matches!(state, "R" | "S" | "D" | "I"))
}

// 不能把碰巧占据默认端口的另一个服务当成目标。只读取主进程 fd 和本机监听表。
fn listener_inode(line: &str, port: u16) -> Option<u64> {
    let mut fields = line.split_ascii_whitespace();
    let (ip, hex) = fields.nth(1)?.split_once(':')?;
    if !matches!(
        ip,
        "0100007F" | "00000000" | "00000000000000000000000000000000"
    ) || u16::from_str_radix(hex, 16).ok()? != port
        || fields.nth(1)? != "0A"
    {
        return None;
    }
    fields.nth(5)?.parse().ok()
}

fn verify_process(pid: u32, port: Option<u16>) -> Check<()> {
    let stat =
        fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| "主进程不存在或状态不可读")?;
    if !live_process(&stat) {
        return Err("主进程已停止或处于异常状态");
    }
    let Some(port) = port else {
        return Ok(());
    };
    let mut listeners = Vec::new();
    let mut line = String::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let unreadable = "本机监听表不可读或超过复核上限";
        let file = fs::File::open(path).map_err(|_| unreadable)?;
        let mut reader = BufReader::new(file.take(2 * 1024 * 1024));
        loop {
            line.clear();
            if reader.read_line(&mut line).map_err(|_| unreadable)? == 0 {
                break;
            }
            if let Some(inode) = listener_inode(&line, port) {
                listeners.push(inode);
            }
        }
        if reader.get_ref().limit() == 0 {
            return Err(unreadable);
        }
        // 若有 IPv4 监听，不接受仅持有 IPv6 通配套接字的另一进程。
        if !listeners.is_empty() {
            break;
        }
    }
    if !listeners.is_empty() {
        let fds =
            fs::read_dir(format!("/proc/{pid}/fd")).map_err(|_| "无法复核主进程监听端口归属")?;
        for fd in fds.take(8192).flatten() {
            if let Ok(link) = fs::read_link(fd.path())
                && let Some(inode) = link
                    .to_str()
                    .and_then(|s| s.strip_prefix("socket:["))
                    .and_then(|s| s.strip_suffix(']'))
                    .and_then(|n| n.parse::<u64>().ok())
                && let Some(index) = listeners.iter().position(|&n| n == inode)
            {
                listeners.swap_remove(index);
                if listeners.is_empty() {
                    return Ok(());
                }
            }
        }
    }
    Err("未确认主进程持有本机默认监听端口，请核实自定义端口、套接字激活或代理配置")
}

fn http_status(line: &[u8]) -> Check<u16> {
    let invalid = "未收到有效的本机 HTTP 状态行";
    let line = line.strip_suffix(b"\r\n").ok_or(invalid)?;
    let mut parts = line.split(|b| *b == b' ');
    if !matches!(parts.next(), Some(b"HTTP/1.0" | b"HTTP/1.1")) {
        return Err(invalid);
    }
    let code = parts
        .next()
        .filter(|v| v.len() == 3 && v.iter().all(u8::is_ascii_digit))
        .ok_or(invalid)?;
    if parts.next().is_none() {
        return Err(invalid);
    }
    let code = std::str::from_utf8(code)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(invalid)?;
    if !(100..600).contains(&code) {
        return Err(invalid);
    }
    Ok(code)
}

fn require_http_success(code: u16) -> Check<()> {
    if !(200..400).contains(&code) {
        return Err("本机 HTTP 响应不是 2xx/3xx，请核实默认虚拟主机与业务状态");
    }
    Ok(())
}

async fn probe(port: u16, evidence: &mut Vec<String>) -> Check<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| "无法连接本机默认端口")?;
    if port != 80 {
        return Ok(format!(
            "主进程监听且本机 TCP {port} 可连接，不验证业务协议"
        ));
    }
    stream
        .write_all(b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await
        .map_err(|_| "本机 HTTP 请求失败")?;
    let mut line = Vec::new();
    tokio::io::BufReader::new(stream.take(1024))
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| "无法读取本机 HTTP 状态")?;
    let code = http_status(&line)?;
    if let Err(reason) = require_http_success(code) {
        evidence.push(format!("本机 TCP 80 可连接，HEAD / 返回 HTTP {code}"));
        return Err(reason);
    }
    Ok(format!(
        "主进程监听且本机 TCP 80 可连接，HEAD / 返回 HTTP {code}（不跟随跳转）"
    ))
}

async fn verify(unit: &str, before: &str, evidence: &mut Vec<String>) -> Check<String> {
    let text = show(&[unit], "Id,LoadState,NeedDaemonReload,ActiveState,SubState,Result,Type,RemainAfterExit,MainPID,InvocationID").await?;
    let pid = verified_pid(&text, unit, before)?;
    let port = default_port(unit);
    let Some(pid) = pid else {
        if port.is_some() {
            return Err("已知网络服务没有可复核的常驻主进程");
        }
        return Ok("一次性服务 active (exited)，无需常驻进程，无已知端口或 HTTP 检查".into());
    };
    tokio::task::spawn_blocking(move || verify_process(pid, port))
        .await
        .map_err(|_| "主进程复核中断")??;
    if let Some(port) = port {
        let check = timeout(Duration::from_millis(900), probe(port, evidence))
            .await
            .map_err(|_| "本机端口或 HTTP 复核超时")??;
        Ok(format!("主进程存活，{check}"))
    } else {
        Ok("主进程存活，无已知默认端口，未检查 TCP 或 HTTP".into())
    }
}

async fn wait_ready(unit: &str, before: &str, evidence: &mut Vec<String>) -> Check<String> {
    if let Some(port) = default_port(unit) {
        evidence.push(format!(
            "复核本机默认端口 127.0.0.1:{port}，不探测自定义端口"
        ));
    }
    // 只重试只读复核，不重发重启命令。
    let mut last = "重启后未取得服务状态";
    for pause in [350, 500, 800] {
        sleep(Duration::from_millis(pause)).await;
        match verify(unit, before, evidence).await {
            Ok(detail) => return Ok(detail),
            Err(reason) => last = reason,
        }
    }
    Err(last)
}

pub(super) async fn execute(
    access: &Access,
    state: &AppState,
    params: &Value,
) -> Result<ToolOutcome, AppError> {
    let unit = authorize(access, params).await?;
    let mut evidence = Vec::new();
    let guard = if unit == "nginx.service" {
        let Ok(guard) = crate::website::SITE_CHANGES.try_lock() else {
            return Ok(outcome(
                "failed",
                "网站配置正在变更，未执行重启",
                evidence,
                "warning",
            ));
        };
        Some(guard)
    } else {
        None
    };
    let before = match timeout(Duration::from_secs(8), preflight(unit, &mut evidence))
        .await
        .unwrap_or(Err("预检超时"))
    {
        Ok(before) => before,
        Err(reason) => {
            return Ok(outcome(
                "failed",
                format!("{unit} 预检失败，未执行重启：{reason}"),
                evidence,
                "critical",
            ));
        }
    };
    // 预检期间管理员可能收回目标范围。实际变更仍走统一 service_action 确认与审计。
    authorize(access, params).await?;
    let action = ops::service_action(unit, "restart", true, &access.actor, &access.ip, state).await;
    drop(guard);
    if let Err(error) = action {
        let status = if error.code() == "command_timeout" {
            "unknown"
        } else {
            "failed"
        };
        return Ok(outcome(
            status,
            format!(
                "{unit} 重启命令未确认成功（{}），请核实实际状态",
                error.code()
            ),
            evidence,
            "critical",
        ));
    }
    evidence.push("systemctl restart 已正常返回".into());
    let check = timeout(
        Duration::from_secs(5),
        wait_ready(unit, &before, &mut evidence),
    )
    .await
    .unwrap_or(Err("重启后等待与复核超时"));
    Ok(match check {
        Ok(detail) => {
            evidence.push(format!("新运行批次 active：{detail}"));
            outcome(
                "succeeded",
                format!("{unit} 已重启，新运行批次 active；{detail}"),
                evidence,
                "ok",
            )
        }
        Err(reason) => outcome(
            "unknown",
            format!("{unit} 重启命令已返回，未确认恢复：{reason}"),
            evidence,
            "critical",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = "Id=worker.service\nLoadState=loaded\nNeedDaemonReload=no\nActiveState=active\nSubState=running\nResult=success\nType=simple\nMainPID=44\nInvocationID=new\n";

    #[test]
    fn active_alone_does_not_prove_a_restart_or_a_live_process() {
        let verify = |text: &str| verified_pid(text, "worker.service", "old");
        assert_eq!(verify(RUNNING), Ok(Some(44)));
        for (from, to) in [
            ("worker.service", "alias.service"),
            ("LoadState=loaded", "LoadState=masked"),
            ("Reload=no", "Reload=yes"),
            ("State=active", "State=failed"),
            ("Result=success", "Result=timeout"),
            ("ID=new", "ID=old"),
            ("ID=new", "ID="),
            ("MainPID=44", "MainPID=0"),
            ("running", "exited"),
        ] {
            assert!(verify(&RUNNING.replace(from, to)).is_err(), "{to}");
        }
        let exited = RUNNING
            .replace("running", "exited")
            .replace("simple", "oneshot")
            .replace("MainPID=44", "MainPID=0\nRemainAfterExit=yes");
        assert_eq!(verify(&exited), Ok(None));
        assert!(verify(&exited.replace("Exit=yes", "Exit=no")).is_err());
        assert!(live_process("44 (worker ) helper) S 1 2"));
        assert!(!live_process("44 (worker) Z 1 2"));
        assert!(!live_process("44 (worker) T 1 2"));
    }

    #[test]
    fn missing_inactive_or_duplicate_dependency_results_block_restart() {
        let deps =
            || dependencies("Requires=a.service b.target\nRequisite=\nBindsTo=a.service").unwrap();
        let a = "Id=a.service\nLoadState=loaded\nActiveState=active";
        let b = "Id=b.target\nLoadState=loaded\nActiveState=active";
        assert!(dependencies_ready(deps(), &format!("{b}\n\n{a}\n")).is_ok());
        assert!(dependencies_ready(deps(), a).is_err());
        assert!(dependencies_ready(deps(), &format!("{a}\n\n{a}")).is_err());
        let failed = format!("{a}\n\n{}", b.replace("active", "failed"));
        let reason = dependencies_ready(deps(), &failed).unwrap_err();
        assert!(!reason.contains("b.target"));
        assert!(dependencies("Requires=*.service\nRequisite=\nBindsTo=").is_err());
        assert!(dependencies("Requires=\nRequisite=").is_err());
    }

    #[test]
    fn default_port_only_accepts_matching_local_listeners() {
        let line = "0: 0100007F:0050 00000000:0000 0A 0:0 0:0 0 1000 0 1789 1";
        assert_eq!(listener_inode(line, 80), Some(1789));
        assert_eq!(
            listener_inode(&line.replace("0100007F", "00000000"), 80),
            Some(1789)
        );
        assert_eq!(
            listener_inode(&line.replace("0100007F", "010200C0"), 80),
            None
        );
        assert_eq!(listener_inode(&line.replace("0A", "01"), 80), None);
        assert_eq!(listener_inode(line, 22), None);
        assert_eq!(default_port("nginx-8080.service"), None);
    }

    #[test]
    fn http_check_rejects_error_responses_and_truncated_or_malformed_lines() {
        assert_eq!(http_status(b"HTTP/1.1 204 No Content\r\n"), Ok(204));
        assert_eq!(http_status(b"HTTP/1.0 301 Moved\r\n"), Ok(301));
        for line in [
            "HTTP/1.1 100 Continue\r\n",
            "HTTP/1.1 404 Missing\r\n",
            "HTTP/1.1 503 secret\r\n",
            "200 OK\r\n",
            "HTTP/1.1 200 OK",
            "HTTP/1.1 +20 OK\r\n",
            "HTTP/1.1 2000 OK\r\n",
        ] {
            let reason = http_status(line.as_bytes())
                .and_then(require_http_success)
                .unwrap_err();
            assert!(!reason.contains("secret"));
        }
    }
}
