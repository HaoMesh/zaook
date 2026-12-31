//! 工具清单、按权限过滤的视图、只读证据采集与逐次审批后的写入执行。
//!
//! 元数据均为静态文本，不含凭据、用户数据或原始诊断输出。

use axum::{Json, Router, http::StatusCode, routing::get};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    api::{ApiResponse, AppState},
    error::AppError,
    hub::Access,
    hub_common::{bad, now_unix},
};

mod actions;
pub(crate) mod intercept;
mod intercept_api;
mod ops_restart;
mod rooms;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ParamSpec {
    pub name: String,
    pub kind: String,
    pub required: bool,
    pub description: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ToolSpec {
    pub id: String,
    pub title: String,
    pub connector: String,
    pub description: String,
    pub classification: String,
    pub approval: String,
    pub permission: String,
    pub parameters: Vec<ParamSpec>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SkillSpec {
    pub id: String,
    pub title: String,
    pub description: String,
    pub default_tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConnectorView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub available: bool,
    pub tools: Vec<ToolView>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ToolView {
    #[serde(flatten)]
    pub spec: ToolSpec,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolOutcome {
    pub status: &'static str,
    pub summary: String,
    pub evidence: Vec<String>,
    pub alert: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct WritePlan {
    pub tool_id: String,
    pub classification: &'static str,
    pub params: Value,
    pub summary: String,
    pub resource: String,
}

// ---------------------------------------------------------------------------
// 静态清单
// ---------------------------------------------------------------------------

const CONNECTORS: &[(&str, &str, &str, &str)] = &[
    (
        "zaook_ops",
        "运维检查",
        "汇总资源、远程服务器、服务、网站与安全指标；逐次审批后可重启服务或续签证书。",
        "运维",
    ),
    (
        "zaook_backups",
        "备份",
        "检查最近备份状态，并在逐次审批后创建系统、网站或数据库备份。",
        "数据保护",
    ),
    (
        "zaook_apps",
        "应用",
        "查看应用操作与已安装实例健康状态，逐次审批后可重启应用。",
        "应用",
    ),
    (
        "zaook_accounts",
        "账号",
        "汇总已授权外部连接的健康、额度与到期状态。",
        "账号",
    ),
    (
        "zaook_mail",
        "邮箱",
        "汇总邮箱账号与同步异常计数，逐次审批后可发送邮件。",
        "通信",
    ),
    (
        "zaook_agent_rooms",
        "Agent 房间",
        "查看房间与合并预览，逐次审批后可发送消息、接力或批准合并。",
        "协作",
    ),
];

const CONNECTOR_TOOLS: &[(&str, &[&str])] = &[
    (
        "zaook_ops",
        &[
            "certificate.renew",
            "certificates.expiry.read",
            "disk.inodes.read",
            "disk.usage.read",
            "docker.usage.read",
            "firewall.status.read",
            "metrics.read",
            "ports.list",
            "process.detail.read",
            "processes.list",
            "remote_servers.read",
            "service.logs.read",
            "service.restart",
            "services.dependencies.read",
            "services.list",
            "ssh.status.read",
            "system.health.read",
            "website.health.read",
        ],
    ),
    ("zaook_backups", &["backup.create", "backup.status.read"]),
    (
        "zaook_apps",
        &["app.restart", "apps.list", "apps.status.read"],
    ),
    ("zaook_accounts", &["connections.list"]),
    ("zaook_mail", &["mail.send", "mail.summary"]),
    (
        "zaook_agent_rooms",
        &[
            "room.handoff",
            "room.merge.approve",
            "room.merge.preview",
            "room.message.send",
            "rooms.list",
        ],
    ),
];

const SKILLS: &[(&str, &str, &str, &[&str])] = &[
    (
        "full_inspection",
        "全面巡检",
        "汇总面板、资源、远程服务器、服务、网站、安全策略、备份、证书与应用的只读状态。",
        &[
            "system.health.read",
            "metrics.read",
            "disk.usage.read",
            "disk.inodes.read",
            "docker.usage.read",
            "processes.list",
            "ports.list",
            "services.list",
            "services.dependencies.read",
            "service.logs.read",
            "website.health.read",
            "firewall.status.read",
            "ssh.status.read",
            "backup.status.read",
            "certificates.expiry.read",
            "apps.status.read",
            "remote_servers.read",
        ],
    ),
    (
        "disk_triage",
        "磁盘空间排查",
        "检查磁盘容量、inode、Docker 用量与面板数据库状态。",
        &[
            "disk.usage.read",
            "disk.inodes.read",
            "docker.usage.read",
            "system.health.read",
        ],
    ),
    (
        "service_triage",
        "服务诊断",
        "结合服务状态、强依赖、日志错误计数、进程与端口统计诊断异常。",
        &[
            "services.list",
            "services.dependencies.read",
            "service.logs.read",
            "processes.list",
            "ports.list",
            "system.health.read",
            "metrics.read",
        ],
    ),
    (
        "security_review",
        "网络安全巡检",
        "核对防火墙、SSH 登录策略风险与本机监听端口统计。",
        &["firewall.status.read", "ssh.status.read", "ports.list"],
    ),
    (
        "room_review",
        "协作检查",
        "查看房间列表与待合并预览，不批准合并。",
        &["rooms.list", "room.merge.preview"],
    ),
    (
        "backup_review",
        "备份检查",
        "核对最近备份记录与应用操作状态。",
        &["backup.status.read", "apps.status.read"],
    ),
    (
        "account_review",
        "账号巡检",
        "汇总授权绑定的外部连接健康与额度情况。",
        &["connections.list"],
    ),
    (
        "certificate_review",
        "证书检查",
        "检查证书有效期、授权站点的本机 HTTP 状态与面板数据库健康。",
        &[
            "certificates.expiry.read",
            "website.health.read",
            "system.health.read",
        ],
    ),
];

fn param(name: &str, kind: &str, required: bool, description: &str, options: &[&str]) -> ParamSpec {
    ParamSpec {
        name: name.into(),
        kind: kind.into(),
        required,
        description: description.into(),
        options: options.iter().map(|s| (*s).into()).collect(),
    }
}

fn check_description(id: &str) -> &'static str {
    match id {
        "system.health.read" => "读取面板与数据库健康状态，仅返回固定指标与告警级别。",
        "metrics.read" => "读取处理器与内存使用率的最新采样。",
        "disk.usage.read" => "读取磁盘空间占用与剩余容量。",
        "disk.inodes.read" => "读取根分区 inode 使用率。",
        "services.list" => "统计 systemd 服务总数、活跃与失败数量，不返回服务描述。",
        "website.health.read" => "按状态码分组汇总授权网站的本机 HTTP 检查结果，不返回响应正文。",
        "docker.usage.read" => {
            "汇总本机 Docker 各类磁盘占用，仅适用于未限制 Docker 资源范围的账号。"
        }
        "firewall.status.read" => "检查本机防火墙后端的激活状态，不返回规则明细。",
        "ssh.status.read" => "汇总 SSH 全局 root 登录、口令与空口令策略风险。",
        "processes.list" => "汇总单进程 CPU 与内存使用峰值，不返回命令行。",
        "ports.list" => "统计本机 TCP 监听与 UDP 绑定数量。",
        "services.dependencies.read" => {
            "汇总授权范围内 systemd 服务之间的强依赖异常，不返回依赖明细。"
        }
        "service.logs.read" => "汇总授权服务近期 journal 错误计数，不返回日志原文。",
        "backup.status.read" => "检查最近一次备份时间与执行结果。",
        "certificates.expiry.read" => "统计即将到期与已过期的证书数量。",
        "apps.status.read" => "读取应用操作与运行状态的汇总计数。",
        "remote_servers.read" => {
            "汇总本人远程服务器的已记录状态，仅显示计数、最近异常节点编号与检查时间。"
        }
        _ => "读取只读运行指标。",
    }
}

fn tool_spec(id: &str) -> Option<ToolSpec> {
    if let Some(&(_, title, permission)) = crate::health_center::CHECKS.iter().find(|c| c.0 == id) {
        let connector = match id {
            "backup.status.read" => "zaook_backups",
            "apps.status.read" => "zaook_apps",
            _ => "zaook_ops",
        };
        return Some(ToolSpec {
            id: id.into(),
            title: title.into(),
            connector: connector.into(),
            description: check_description(id).into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: permission.into(),
            parameters: Vec::new(),
        });
    }
    let spec = match id {
        "process.detail.read" => ToolSpec {
            id: id.into(),
            title: "进程详情".into(),
            connector: "zaook_ops".into(),
            description: "按 PID 读取单个进程的只读详情（名称、状态、线程、内存与 CPU 时间），不返回命令行、环境变量或打开的文件。".into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: "ops.read".into(),
            parameters: vec![param(
                "pid",
                "integer",
                true,
                "目标进程 PID（正整数）",
                &[],
            )],
        },
        "service.restart" => ToolSpec {
            id: id.into(),
            title: "重启服务".into(),
            connector: "zaook_ops".into(),
            description: "预检服务配置与强依赖，重启后复核 active、适用的主进程及已知本机默认端口和 HTTP 状态。".into(),
            classification: "sensitive_write".into(),
            approval: "always".into(),
            permission: "services.manage".into(),
            parameters: vec![param(
                "unit",
                "string",
                true,
                "systemd 服务单元名，如 nginx.service",
                &[],
            )],
        },
        "backup.create" => ToolSpec {
            id: id.into(),
            title: "创建备份".into(),
            connector: "zaook_backups".into(),
            description: "按类型创建系统、网站或数据库备份，并核验归档文件已写入。".into(),
            classification: "write".into(),
            approval: "always".into(),
            permission: "backups.manage".into(),
            parameters: vec![
                param(
                    "kind",
                    "enum",
                    true,
                    "备份类型",
                    &["system", "website", "database"],
                ),
                param(
                    "target_id",
                    "string",
                    false,
                    "备份目标 ID，system 可留空",
                    &[],
                ),
                param("name", "string", false, "备份名称，留空时自动生成", &[]),
            ],
        },
        "apps.list" => ToolSpec {
            id: id.into(),
            title: "应用实例列表".into(),
            connector: "zaook_apps".into(),
            description: "汇总已安装应用实例的数量与健康状态，最多展示 12 条。".into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: "apps.read".into(),
            parameters: Vec::new(),
        },
        "connections.list" => ToolSpec {
            id: id.into(),
            title: "账号列表".into(),
            connector: "zaook_accounts".into(),
            description: "汇总授权绑定的外部账号健康、额度与到期状态，不含名称与凭据。".into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: "connections.read".into(),
            parameters: Vec::new(),
        },
        "mail.summary" => ToolSpec {
            id: id.into(),
            title: "邮箱汇总".into(),
            connector: "zaook_mail".into(),
            description: "统计聚合邮箱账号总数、启用数与同步异常数，不含邮件内容。".into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: "mail.read".into(),
            parameters: Vec::new(),
        },
        "rooms.list" => ToolSpec {
            id: id.into(),
            title: "Agent 房间列表".into(),
            connector: "zaook_agent_rooms".into(),
            description: "列出 Agent 协作房间数量与名称。".into(),
            classification: "read".into(),
            approval: "never".into(),
            permission: "agents.read".into(),
            parameters: Vec::new(),
        },
        _ => return actions::spec(id).or_else(|| rooms::spec(id)),
    };
    Some(spec)
}

pub(crate) fn catalog() -> Vec<ToolSpec> {
    let mut items = Vec::new();
    for entry in CONNECTOR_TOOLS {
        for &id in entry.1 {
            if let Some(spec) = tool_spec(id) {
                items.push(spec);
            }
        }
    }
    items
}

pub(crate) fn find(id: &str) -> Option<ToolSpec> {
    tool_spec(id)
}

pub(crate) fn skills() -> Vec<SkillSpec> {
    SKILLS
        .iter()
        .map(|&(id, title, description, defaults)| SkillSpec {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            default_tools: defaults.iter().map(|s| (*s).into()).collect(),
        })
        .collect()
}

fn module_gate(id: &str) -> Option<&'static str> {
    match id {
        "mail.summary" | "mail.send" => Some("mail"),
        "rooms.list" | "room.message.send" | "room.handoff" | "room.merge.preview"
        | "room.merge.approve" => Some("agents"),
        "backup.status.read" | "backup.create" => Some("backups"),
        "certificates.expiry.read" | "certificate.renew" => Some("certificate"),
        "website.health.read" => Some("website"),
        "docker.usage.read" => Some("docker"),
        "firewall.status.read" => Some("firewall"),
        "ssh.status.read" => Some("ssh"),
        "process.detail.read"
        | "processes.list"
        | "ports.list"
        | "services.list"
        | "services.dependencies.read"
        | "service.logs.read"
        | "service.restart" => Some("ops"),
        "apps.list" | "apps.status.read" | "app.restart" => Some("settings"),
        _ => None,
    }
}

fn permitted(spec: &ToolSpec, allows: impl Fn(&str) -> bool) -> bool {
    allows(&spec.permission) && (!spec.id.starts_with("room.") || allows("agents.read"))
}

fn enabled(access: &Access, spec: &ToolSpec) -> bool {
    module_gate(&spec.id).is_none_or(|id| access.state.modules.is_enabled(id))
}

pub(crate) fn available(access: &Access, spec: &ToolSpec) -> bool {
    permitted(spec, |p| access.allows(p)) && enabled(access, spec)
}

pub(crate) fn tool_choices(access: &Access) -> Vec<ToolSpec> {
    catalog()
        .into_iter()
        .filter(|spec| available(access, spec))
        .collect()
}

pub(crate) fn connector_tools(access: &Access, id: &str) -> Option<Vec<ToolView>> {
    if !CONNECTORS.iter().any(|entry| entry.0 == id) {
        return None;
    }
    let ids = CONNECTOR_TOOLS
        .iter()
        .find(|entry| entry.0 == id)
        .map(|entry| entry.1)?;
    Some(
        ids.iter()
            .filter_map(|&tool_id| tool_spec(tool_id))
            .map(|spec| {
                let available = available(access, &spec);
                ToolView { spec, available }
            })
            .collect(),
    )
}

pub(crate) fn connectors(access: &Access) -> Vec<ConnectorView> {
    CONNECTORS
        .iter()
        .map(|&(id, name, description, category)| {
            let tools = connector_tools(access, id).unwrap_or_default();
            let available = tools.iter().any(|tool| tool.available);
            ConnectorView {
                id: id.into(),
                name: name.into(),
                description: description.into(),
                category: category.into(),
                available,
                tools,
            }
        })
        .collect()
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .merge(intercept_api::routes())
        .route("/connectors", get(list_connectors))
        .route("/connectors/{id}/tools", get(list_connector_tools))
}

async fn list_connectors(access: Access) -> Result<Json<ApiResponse<Value>>, AppError> {
    let items = connectors(&access);
    Ok(Json(ApiResponse {
        data: json!({ "items": items }),
    }))
}

async fn list_connector_tools(
    access: Access,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    let items = connector_tools(&access, &id).ok_or_else(|| {
        AppError::api(StatusCode::NOT_FOUND, "connector_not_found", "连接器不存在")
    })?;
    Ok(Json(ApiResponse {
        data: json!({ "items": items }),
    }))
}

// ---------------------------------------------------------------------------
// 公共校验与文本整理
// ---------------------------------------------------------------------------

fn unavailable_tool(message: impl Into<String>) -> AppError {
    AppError::api(StatusCode::SERVICE_UNAVAILABLE, "tool_unavailable", message)
}

fn authorize_read(spec: &ToolSpec, allows: impl Fn(&str) -> bool) -> Result<(), AppError> {
    if !permitted(spec, allows) {
        return Err(AppError::forbidden(
            "tool_forbidden",
            format!("当前角色无权使用工具：{}", spec.title),
        ));
    }
    if spec.classification != "read" {
        return Err(bad("invalid_tool", "该工具不是只读工具"));
    }
    Ok(())
}

fn authorize_write(spec: &ToolSpec, allows: impl Fn(&str) -> bool) -> Result<(), AppError> {
    if !permitted(spec, allows) {
        return Err(AppError::forbidden(
            "tool_forbidden",
            format!("当前角色无权使用工具：{}", spec.title),
        ));
    }
    if !matches!(spec.classification.as_str(), "write" | "sensitive_write")
        || spec.approval != "always"
    {
        return Err(bad("invalid_tool", "该工具不是逐次审批的写入工具"));
    }
    Ok(())
}

fn require_enabled(access: &Access, spec: &ToolSpec) -> Result<(), AppError> {
    if !enabled(access, spec) {
        return Err(unavailable_tool(format!("{}所需模块未启用", spec.title)));
    }
    Ok(())
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn truncate(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(text.len().min(limit));
    let mut chars = text.chars();
    for _ in 0..limit {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn outcome(
    status: &'static str,
    summary: impl Into<String>,
    evidence: Vec<String>,
    alert: &'static str,
) -> ToolOutcome {
    ToolOutcome {
        status,
        summary: truncate(&sanitize(&summary.into()), 600),
        evidence: evidence
            .into_iter()
            .take(12)
            .map(|line| truncate(&sanitize(&line), 300))
            .collect(),
        alert: Some(alert.into()),
    }
}

// ---------------------------------------------------------------------------
// 只读执行
// ---------------------------------------------------------------------------

pub(crate) async fn execute_read(
    access: &Access,
    state: &AppState,
    tool_id: &str,
    connection_ids: &[i64],
    params: &Value,
) -> Result<ToolOutcome, AppError> {
    let spec =
        find(tool_id).ok_or_else(|| bad("invalid_tool", format!("工具不存在：{tool_id}")))?;
    authorize_read(&spec, |p| access.allows(p))?;
    require_enabled(access, &spec)?;
    let params = validate_read_params(&spec, params)?;

    if tool_id == "process.detail.read" {
        return Ok(process_detail(&params));
    }
    if crate::health_center::CHECKS.iter().any(|c| c.0 == tool_id) {
        return health_check(access, tool_id).await;
    }
    match tool_id {
        "connections.list" => connections_summary(state, access.user_id, connection_ids).await,
        "mail.summary" => mail_summary(state).await,
        "apps.list" => apps_summary(state).await,
        "rooms.list" => rooms_summary(state).await,
        "room.merge.preview" => rooms::preview(access).await,
        _ => Err(bad("invalid_tool", format!("不支持的只读工具：{tool_id}"))),
    }
}

async fn health_check(access: &Access, tool_id: &str) -> Result<ToolOutcome, AppError> {
    let mut items = crate::health_center::inspect(access, &[tool_id.to_string()]).await?;
    let Some(check) = items.drain(..).next() else {
        return Ok(outcome(
            "unknown",
            "未获取到检查结果",
            Vec::new(),
            "unknown",
        ));
    };
    let alert: &'static str = match check.status.as_str() {
        "ok" => "ok",
        "warning" => "warning",
        "critical" => "critical",
        _ => "unknown",
    };
    let detail = truncate(&sanitize(&check.detail), 240);
    let status = if alert == "unknown" {
        "unknown"
    } else {
        "succeeded"
    };
    Ok(outcome(
        status,
        format!("{}：{}｜{}", check.title, check.status, detail),
        vec![format!("{}：{}｜{}", check.title, check.status, detail)],
        alert,
    ))
}

/// Validates public parameters for read-only tools. Values are normalized to
/// trimmed strings because the bot UI transports every parameter as text.
pub(crate) fn validate_read_params(spec: &ToolSpec, params: &Value) -> Result<Value, AppError> {
    let obj = match params {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return Err(bad("invalid_tool_params", "工具参数必须为 JSON 对象")),
    };
    for key in obj.keys() {
        if !spec.parameters.iter().any(|p| p.name == *key) {
            return Err(bad("invalid_tool_params", format!("不支持的参数：{key}")));
        }
    }
    let mut out = Map::new();
    for p in &spec.parameters {
        let value = match obj.get(&p.name) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) if p.kind == "integer" => n.to_string(),
            _ => {
                return Err(bad(
                    "invalid_tool_params",
                    format!("参数 {} 格式无效", p.name),
                ));
            }
        };
        if value.is_empty() {
            if p.required {
                return Err(bad(
                    "invalid_tool_params",
                    format!("缺少必填参数：{}", p.name),
                ));
            }
            continue;
        }
        if p.kind == "enum" && !p.options.iter().any(|o| o == &value) {
            return Err(bad(
                "invalid_tool_params",
                format!("参数 {} 取值无效", p.name),
            ));
        }
        if p.kind == "integer" && (value.len() > 12 || value.parse::<u64>().is_err()) {
            return Err(bad(
                "invalid_tool_params",
                format!("参数 {} 必须为非负整数", p.name),
            ));
        }
        out.insert(p.name.clone(), Value::String(value));
    }
    Ok(Value::Object(out))
}

#[derive(Debug)]
struct ProcStat {
    comm: String,
    state: String,
    ppid: u64,
    utime: u64,
    stime: u64,
    threads: u64,
    vsize: u64,
    rss_pages: u64,
}

fn parse_proc_stat(raw: &str) -> Option<ProcStat> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    if close <= open || !raw[..open].trim().chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let comm = raw[open + 1..close].to_string();
    let rest: Vec<&str> = raw[close + 1..].split_whitespace().collect();
    if rest.len() < 22 {
        return None;
    }
    let num = |index: usize| -> Option<u64> { rest.get(index)?.parse().ok() };
    Some(ProcStat {
        comm,
        state: rest[0].to_string(),
        ppid: num(1)?,
        utime: num(11)?,
        stime: num(12)?,
        threads: num(17)?,
        vsize: num(20)?,
        rss_pages: num(21)?,
    })
}

fn status_kb(status: &str, field: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        let rest = line
            .strip_prefix(field)?
            .trim_start()
            .strip_prefix(':')?
            .trim();
        let mut parts = rest.split_whitespace();
        let value = parts.next()?.parse::<u64>().ok()?;
        match parts.next() {
            None | Some("kB") => Some(value),
            _ => None,
        }
    })
}

fn process_detail(params: &Value) -> ToolOutcome {
    let pid = params
        .get("pid")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse::<u32>().ok())
        .filter(|pid| *pid > 0);
    let Some(pid) = pid else {
        return outcome("failed", "进程 PID 必须为正整数", Vec::new(), "unknown");
    };
    let stat_raw = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return outcome(
                "failed",
                format!("进程 {pid} 不存在或已退出"),
                Vec::new(),
                "unknown",
            );
        }
        Err(_) => {
            return outcome(
                "failed",
                format!("无法读取进程 {pid} 的只读状态"),
                Vec::new(),
                "unknown",
            );
        }
    };
    let Some(stat) = parse_proc_stat(&stat_raw) else {
        return outcome(
            "failed",
            format!("无法解析进程 {pid} 的只读状态"),
            Vec::new(),
            "unknown",
        );
    };
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    // SAFETY: sysconf only reads static system limits and accepts these constants.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = if page_size > 0 {
        page_size as u64
    } else {
        4096
    };
    // SAFETY: same as above; _SC_CLK_TCK is the clock tick rate for utime/stime.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = if hz > 0 { hz as f64 } else { 100.0 };
    let rss_bytes = status_kb(&status, "VmRSS")
        .map_or(stat.rss_pages.saturating_mul(page_size), |kb| {
            kb.saturating_mul(1024)
        });
    let vsize_bytes = status_kb(&status, "VmSize").map_or(stat.vsize, |kb| kb.saturating_mul(1024));
    let threads = status_kb(&status, "Threads").unwrap_or(stat.threads);
    let cpu_secs = (stat.utime.saturating_add(stat.stime)) as f64 / hz;
    let comm = truncate(&sanitize(&stat.comm), 64);
    let state = truncate(&sanitize(&stat.state), 8);
    let mib = 1024.0 * 1024.0;
    let summary = format!(
        "进程 {pid}（{comm}）状态 {state}，线程 {threads}，RSS {:.1} MiB，CPU {:.2} 秒",
        rss_bytes as f64 / mib,
        cpu_secs
    );
    outcome(
        "succeeded",
        summary,
        vec![
            format!("PID：{pid}｜名称：{comm}｜状态：{state}"),
            format!("父进程：{}｜线程：{threads}", stat.ppid),
            format!(
                "内存 RSS：{:.1} MiB｜虚拟内存：{:.1} MiB",
                rss_bytes as f64 / mib,
                vsize_bytes as f64 / mib
            ),
            format!(
                "CPU 时间：{cpu_secs:.2} 秒（用户 {:.2} + 内核 {:.2}）",
                stat.utime as f64 / hz,
                stat.stime as f64 / hz
            ),
        ],
        "ok",
    )
}

fn worst_health(healths: &[&str]) -> &'static str {
    let mut worst = "ok";
    for &health in healths {
        let rank = |h: &str| match h {
            "critical" => 4,
            "warning" => 3,
            "unknown" => 2,
            _ => 1,
        };
        if rank(health) > rank(worst) {
            worst = match health {
                "critical" => "critical",
                "warning" => "warning",
                "unknown" => "unknown",
                _ => "ok",
            };
        }
    }
    worst
}

async fn connections_summary(
    state: &AppState,
    user_id: i64,
    connection_ids: &[i64],
) -> Result<ToolOutcome, AppError> {
    let rows = crate::connections::summaries(&state.db, user_id, connection_ids).await?;
    if rows.is_empty() {
        return Ok(outcome(
            "succeeded",
            "未授权任何账号",
            Vec::new(),
            "unknown",
        ));
    }
    let mut evidence = Vec::new();
    let mut healths = Vec::new();
    for row in &rows {
        let get_str = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("未知");
        let health = get_str("health");
        healths.push(health);
        let used = row
            .get("quota_used")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "未知".into());
        let limit = row
            .get("quota_limit")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "未知".into());
        let unit = get_str("quota_unit");
        let period = match row.get("quota_period").and_then(Value::as_str) {
            Some("day") => " · 每日",
            Some("month") => " · 每月",
            Some("one_time") => " · 一次性",
            _ => "",
        };
        let expires = row
            .get("expires_on")
            .and_then(Value::as_str)
            .unwrap_or("未设置");
        let active = row
            .get("active_zones")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "未知".into());
        let zones = row
            .get("zone_count")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "未知".into());
        let id = row
            .get("id")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "未知".into());
        let mut line = format!(
            "#{id} {}｜状态 {}｜健康 {}｜额度 {}/{} {} {}｜到期 {}｜区域 {}/{}",
            get_str("kind"),
            get_str("status"),
            health,
            used,
            limit,
            unit,
            period.trim(),
            expires,
            active,
            zones
        );
        for (key, active_key, label) in [
            ("window", "muse_window_active", "5 小时"),
            ("weekly", "muse_weekly_active", "本周"),
        ] {
            if row[active_key] == true
                && let Some(pct) = row["muse_allowance"][key]["usedPercent"].as_f64()
            {
                use std::fmt::Write as _;
                let _ = write!(line, "｜Muse Code {label}快照已用 {pct}%");
            }
        }
        evidence.push(line);
    }
    let alert = worst_health(&healths);
    let _shown = evidence.len().min(12);
    let summary = format!("已检查 {} 个授权账号，最差健康状态：{}", rows.len(), alert);
    Ok(outcome("succeeded", summary, evidence, alert))
}

async fn mail_summary(state: &AppState) -> Result<ToolOutcome, AppError> {
    if !state.modules.is_enabled("mail") {
        return Err(unavailable_tool("邮箱模块未启用"));
    }
    let service = crate::mailagg::MailService::for_state(state)?;
    let accounts = service.store.list_accounts().await?;
    let total = accounts.len();
    let enabled = accounts.iter().filter(|a| a.enabled).count();
    let errors = accounts
        .iter()
        .filter(|a| a.enabled && !a.last_error.is_empty())
        .count();
    let with_password = accounts.iter().filter(|a| a.has_password()).count();
    let latest_sync = accounts.iter().filter_map(|a| a.last_sync_at).max();
    let mut evidence = vec![format!(
        "总数 {total}｜启用 {enabled}｜含凭据 {with_password}｜同步异常 {errors}"
    )];
    if let Some(at) = latest_sync {
        evidence.push(format!("最近同步时间：{at}"));
    }
    let alert = if errors > 0 { "warning" } else { "ok" };
    Ok(outcome(
        "succeeded",
        format!("邮箱账号共 {total} 个，启用 {enabled} 个，同步异常 {errors} 个"),
        evidence,
        alert,
    ))
}

async fn apps_summary(state: &AppState) -> Result<ToolOutcome, AppError> {
    let instances = state.apps.list_instances(state, false).await?;
    let mut evidence = Vec::new();
    let mut healths = Vec::new();
    let mut healthy = 0usize;
    let mut issues = 0usize;
    for inst in &instances {
        let health = match inst.health.status {
            crate::apps::model::HealthStatus::Healthy => {
                healthy += 1;
                "ok"
            }
            crate::apps::model::HealthStatus::Degraded => {
                issues += 1;
                "warning"
            }
            crate::apps::model::HealthStatus::Unhealthy
            | crate::apps::model::HealthStatus::Unavailable => {
                issues += 1;
                "critical"
            }
            _ => "unknown",
        };
        healths.push(health);
        let observed = format!("{:?}", inst.observed_state).to_lowercase();
        evidence.push(format!(
            "{}｜{}｜健康 {}｜状态 {}",
            inst.display_name,
            inst.driver.as_str(),
            health,
            observed
        ));
    }
    let alert = worst_health(&healths);
    Ok(outcome(
        "succeeded",
        format!(
            "应用实例共 {} 个，健康 {} 个，异常 {} 个，最差健康状态：{}",
            instances.len(),
            healthy,
            issues,
            alert
        ),
        evidence,
        alert,
    ))
}

async fn rooms_summary(state: &AppState) -> Result<ToolOutcome, AppError> {
    if !state.modules.is_enabled("agents") {
        return Err(unavailable_tool("Agent 模块未启用"));
    }
    let rooms = crate::agents::store::list_rooms(&state.db).await?;
    let evidence: Vec<String> = rooms
        .iter()
        .take(12)
        .map(|room| {
            format!(
                "房间 #{}：{}",
                room.id,
                truncate(&sanitize(&room.name), 100)
            )
        })
        .collect();
    Ok(outcome(
        "succeeded",
        format!("Agent 房间共 {} 个", rooms.len()),
        evidence,
        "ok",
    ))
}

// ---------------------------------------------------------------------------
// 写入计划
// ---------------------------------------------------------------------------

pub(crate) fn plan_write(tool_id: &str, params: &Value) -> Result<WritePlan, AppError> {
    let spec =
        find(tool_id).ok_or_else(|| bad("invalid_tool", format!("工具不存在：{tool_id}")))?;
    plan_for(&spec, params)
}

fn plan_for(spec: &ToolSpec, params: &Value) -> Result<WritePlan, AppError> {
    let tool_id = spec.id.as_str();
    let classification = match spec.classification.as_str() {
        "sensitive_write" if spec.approval == "always" => "sensitive_write",
        "write" if spec.approval == "always" => "write",
        _ => return Err(bad("invalid_tool", "该工具不能生成逐次审批的写入计划")),
    };
    // 扩展工具自行严格校验公开参数及审批回放时才存在的版本字段。
    if !matches!(tool_id, "service.restart" | "backup.create") {
        let plan = match tool_id {
            "certificate.renew" | "app.restart" | "mail.send" => actions::plan(tool_id, params)?,
            "room.message.send" | "room.handoff" | "room.merge.approve" => {
                rooms::plan(tool_id, params)?
            }
            _ => return Err(bad("invalid_tool", "不支持的写入工具")),
        };
        if plan.tool_id != tool_id || plan.classification != classification {
            return Err(bad("invalid_tool", "写入计划与工具定义不符"));
        }
        return Ok(plan);
    }
    let obj = params
        .as_object()
        .ok_or_else(|| AppError::Validation("工具参数必须为 JSON 对象".into()))?;
    for key in obj.keys() {
        if !spec.parameters.iter().any(|p| p.name == *key) {
            return Err(AppError::Validation(format!("不支持的参数：{key}")));
        }
    }
    let mut canonical = Map::new();
    for p in &spec.parameters {
        let value = match obj.get(&p.name) {
            None => "",
            Some(Value::String(s)) => s.as_str(),
            _ => {
                return Err(AppError::Validation(format!(
                    "参数 {} 必须为字符串",
                    p.name
                )));
            }
        };
        if p.required && value.trim().is_empty() {
            return Err(AppError::Validation(format!("缺少必填参数：{}", p.name)));
        }
        if p.kind == "enum" && !p.options.iter().any(|option| option == value) {
            return Err(AppError::Validation(format!(
                "参数 {} 仅支持：{}",
                p.name,
                p.options.join("、")
            )));
        }
        match p.name.as_str() {
            "unit" if !ops_restart::valid_service(value) => {
                return Err(AppError::Validation(
                    "请指定完整的 .service 服务单元名，不支持模板、套接字或定时器".into(),
                ));
            }
            "target_id" if value.len() > 128 || value.chars().any(char::is_control) => {
                return Err(AppError::Validation(
                    "目标 ID 应为单行，最多 128 个字符".into(),
                ));
            }
            "name"
                if !value.is_empty()
                    && (value.len() > 80
                        || !value.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
                        })
                        || !crate::backup::valid_name(value)) =>
            {
                return Err(AppError::Validation(
                    "备份名称仅支持 1-80 位字母、数字、点、下划线或连字符，且不能以点开头或包含连续点".into(),
                ));
            }
            _ => {}
        }
        canonical.insert(p.name.clone(), Value::String(value.into()));
    }
    let get = |key: &str| canonical.get(key).and_then(Value::as_str).unwrap_or("");
    let (summary, resource) = match tool_id {
        "service.restart" => {
            let unit = get("unit");
            (format!("重启服务 {unit}"), format!("unit:{unit}"))
        }
        "backup.create" => {
            let kind = get("kind");
            let target = get("target_id");
            let name = get("name");
            let suffix = if !name.is_empty() {
                format!("（{name}）")
            } else if !target.is_empty() {
                format!("（目标 {target}）")
            } else {
                String::new()
            };
            (
                format!("创建 {kind} 备份{suffix}"),
                format!(
                    "backup:{kind}:{}",
                    if target.is_empty() { "default" } else { target }
                ),
            )
        }
        _ => {
            return Err(bad("invalid_tool", format!("不支持的写入工具：{tool_id}")));
        }
    };
    Ok(WritePlan {
        tool_id: tool_id.into(),
        classification,
        params: Value::Object(canonical),
        summary,
        resource,
    })
}

// ---------------------------------------------------------------------------
// 写入执行：预检 -> 执行 -> 复核
// ---------------------------------------------------------------------------

fn authorized_write(access: &Access, tool_id: &str) -> Result<ToolSpec, AppError> {
    let spec = find(tool_id).ok_or_else(|| bad("invalid_tool", "工具不存在"))?;
    authorize_write(&spec, |p| access.allows(p))?;
    require_enabled(access, &spec)?;
    Ok(spec)
}

/// 仅在首次生成审批前调用。扩展工具把当前目标版本写入参与审批哈希的参数。
pub(crate) async fn bind_write(access: &Access, plan: &mut WritePlan) -> Result<(), AppError> {
    let spec = authorized_write(access, &plan.tool_id)?;
    if spec.classification != plan.classification {
        return Err(bad("invalid_tool", "写入计划与工具定义不符"));
    }
    match plan.tool_id.as_str() {
        "service.restart" => ops_restart::authorize(access, &plan.params)
            .await
            .map(|_| ()),
        "backup.create" => Ok(()),
        "certificate.renew" | "app.restart" | "mail.send" => actions::bind(access, plan).await,
        "room.message.send" | "room.handoff" | "room.merge.approve" => {
            rooms::bind(access, plan).await
        }
        _ => Err(bad("invalid_tool", "不支持的写入工具")),
    }
}

pub(crate) async fn execute_write(
    access: &Access,
    state: &AppState,
    tool_id: &str,
    params: &Value,
) -> Result<ToolOutcome, AppError> {
    let spec = authorized_write(access, tool_id)?;
    let plan = plan_for(&spec, params)?;
    // 扩展工具在实际执行处复核审批绑定，不重新生成或覆盖已批准的版本。
    match tool_id {
        "service.restart" => ops_restart::execute(access, state, &plan.params).await,
        "backup.create" => create_backup(state, &plan.params).await,
        "certificate.renew" | "app.restart" | "mail.send" => {
            actions::execute(access, state, &plan).await
        }
        "room.message.send" | "room.handoff" | "room.merge.approve" => {
            rooms::execute(access, state, &plan).await
        }
        _ => Err(bad("invalid_tool", format!("不支持的写入工具：{tool_id}"))),
    }
}

async fn create_backup(state: &AppState, params: &Value) -> Result<ToolOutcome, AppError> {
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("system");
    let target_id = params
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    crate::backup_center::validate_target_for_cron(state, kind, target_id)?;
    let name = if name.is_empty() {
        format!("bot-{kind}-{}", now_unix())
    } else {
        name.to_string()
    };
    if !crate::backup::valid_name(&name) {
        return Err(AppError::Validation("备份名称不合法".into()));
    }
    let owned_state = (*state).clone();
    let owned_kind = kind.to_string();
    let owned_target = target_id.to_string();
    let result = tokio::task::spawn_blocking(move || {
        crate::backup_center::create_for_cron(&owned_state, &owned_kind, &owned_target, &name)
    })
    .await;
    let view = match result {
        Ok(Ok(view)) => view,
        Ok(Err(error)) => {
            return Ok(outcome(
                "failed",
                format!(
                    "创建备份失败：{}",
                    truncate(&sanitize(&error.public_message()), 300)
                ),
                vec![format!("类型：{kind}")],
                "critical",
            ));
        }
        Err(_) => {
            return Ok(outcome(
                "failed",
                "创建备份任务中断",
                vec![format!("类型：{kind}")],
                "critical",
            ));
        }
    };
    let filename = view.job.filename.clone();
    let verified =
        crate::backup_center::safe_archive_path(&state.config.storage.db_path, &filename).and_then(
            |path| {
                let len = std::fs::metadata(&path)?.len();
                if len > 0 && len == view.job.size_bytes {
                    Ok(len)
                } else {
                    Err(AppError::Internal(format!(
                        "归档大小 {len} 与记录 {} 不一致",
                        view.job.size_bytes
                    )))
                }
            },
        );
    match verified {
        Ok(len) => Ok(outcome(
            "succeeded",
            format!("已创建备份 {filename}（{len} 字节）"),
            vec![
                format!("文件：{filename}"),
                format!("大小：{len} 字节"),
                "归档文件已写入".into(),
            ],
            "ok",
        )),
        Err(error) => Ok(outcome(
            "failed",
            format!(
                "备份归档校验失败：{}",
                truncate(&sanitize(&error.public_message()), 240)
            ),
            vec![format!("文件：{filename}")],
            "critical",
        )),
    }
}
