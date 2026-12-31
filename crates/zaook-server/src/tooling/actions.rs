//! 敏感写入只接受明确的资源和参数。审批时锁定目标版本，执行时重新取证，
//! 比对通过后使用同一份快照，不从会话、模型回复或最新草稿补全参数。
use super::{
    Access, AppError, AppState, Map, ToolOutcome, ToolSpec, Value, WritePlan, authorize_write, bad,
    outcome, param, require_enabled, unavailable_tool,
};
use crate::{api::FileAccess, certificate};

mod apps;
mod mail;
#[cfg(test)]
mod tests;

pub(super) fn spec(id: &str) -> Option<ToolSpec> {
    let (title, connector, permission, description, parameters) = match id {
        "certificate.renew" => (
            "续签证书",
            "zaook_ops",
            "certificates.manage",
            "按库存 ID 手动续签可续签证书，可能重载已绑定站点的 Nginx；复核有效期及证书与私钥匹配。",
            vec![param(
                "certificate_id",
                "string",
                true,
                "证书库存 ID（正整数）",
                &[],
            )],
        ),
        "app.restart" => (
            "重启托管应用",
            "zaook_apps",
            "apps.manage",
            "仅重启指定部署方案的托管实例。需对应的服务或 Docker 管理权限；重启会短暂中断服务。",
            vec![
                param(
                    "app_id",
                    "string",
                    true,
                    "应用目录 ID，如 sys.nginx 或 docker.gitea",
                    &[],
                ),
                param("variant_id", "enum", true, "部署方案", &["apt", "docker"]),
            ],
        ),
        "mail.send" => (
            "邮件发送入队",
            "zaook_mail",
            "mail.send",
            "将审批所示纯文本邮件加入发送队列，不读取草稿或附加文件。入队不表示送达；参数保存在个人审批记录中，请勿填写密钥。",
            vec![
                param("account_id", "string", true, "聚合邮箱发件账号 ID", &[]),
                param(
                    "to_addrs",
                    "string",
                    true,
                    "收件邮箱，多个地址用逗号分隔",
                    &[],
                ),
                param(
                    "cc_addrs",
                    "string",
                    false,
                    "抄送邮箱，多个地址用逗号分隔",
                    &[],
                ),
                param(
                    "bcc_addrs",
                    "string",
                    false,
                    "密送邮箱，多个地址用逗号分隔",
                    &[],
                ),
                param("subject", "string", true, "邮件主题", &[]),
                param("body_text", "string", true, "纯文本正文", &[]),
            ],
        ),
        _ => return None,
    };
    Some(ToolSpec {
        id: id.into(),
        title: title.into(),
        connector: connector.into(),
        description: description.into(),
        classification: "sensitive_write".into(),
        approval: "always".into(),
        permission: permission.into(),
        parameters,
    })
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.into())
}

fn stale() -> AppError {
    bad(
        "tool_binding_changed",
        "审批快照缺失或资源已变化，请重新提交审批",
    )
}

fn positive_id(raw: &str) -> Result<i64, AppError> {
    if !raw.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid("资源 ID 必须为正整数"));
    }
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("资源 ID 必须为正整数"))
}

fn field<'a>(params: &'a Value, name: &str) -> Result<&'a str, AppError> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("缺少工具参数或类型不正确"))
}

pub(super) fn plan(tool_id: &str, params: &Value) -> Result<WritePlan, AppError> {
    let spec = spec(tool_id).ok_or_else(|| bad("invalid_tool", "不支持的敏感工具"))?;
    let input = params
        .as_object()
        .ok_or_else(|| invalid("工具参数必须为对象"))?;
    if input
        .keys()
        .any(|key| key != "_binding" && !spec.parameters.iter().any(|p| p.name == *key))
    {
        return Err(invalid("包含未声明的工具参数"));
    }
    let mut canonical = Map::new();
    for p in spec.parameters {
        let raw = match input.get(&p.name) {
            Some(Value::String(raw)) => raw.as_str(),
            None if !p.required => "",
            _ => return Err(invalid("缺少工具参数或参数不是字符串")),
        };
        if p.required && raw.trim().is_empty() {
            return Err(invalid("必填参数不能为空"));
        }
        if p.name != "body_text" && raw.chars().any(char::is_control) {
            return Err(invalid("单行参数不能包含控制字符"));
        }
        let value = match p.name.as_str() {
            "certificate_id" | "account_id" => positive_id(raw.trim())?.to_string(),
            "to_addrs" | "cc_addrs" | "bcc_addrs" => mail::addresses(raw.trim())?,
            "subject" | "body_text" => {
                mail::validate_text(&p.name, raw)?;
                raw.to_owned()
            }
            _ => raw.trim().to_owned(),
        };
        if p.kind == "enum" && !p.options.contains(&value) {
            return Err(invalid("部署方案不正确"));
        }
        canonical.insert(p.name, Value::String(value));
    }
    // 只允许回放规范摘要；新请求在 bind 时不得自行指定版本。
    if let Some(binding) = input.get("_binding") {
        let digest = binding
            .as_str()
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
            .ok_or_else(stale)?;
        canonical.insert("_binding".into(), Value::String(digest.to_owned()));
    }
    let params = Value::Object(canonical);
    let (summary, resource) = match tool_id {
        "certificate.renew" => {
            let id = field(&params, "certificate_id")?;
            (
                format!("手动续签证书 #{id}，如已绑定生效站点将测试并重载 Nginx"),
                format!("certificate:{id}"),
            )
        }
        "app.restart" => {
            let app = field(&params, "app_id")?;
            let variant = field(&params, "variant_id")?;
            let target = apps::target(app, variant)?;
            (
                format!("重启托管应用 {app}（{variant}），服务将短暂中断"),
                format!("app:{}", target.instance_id()),
            )
        }
        "mail.send" => {
            let id = field(&params, "account_id")?;
            let count = mail::recipient_count(&params)?;
            (
                format!(
                    "使用邮箱账号 #{id} 将纯文本邮件加入发送队列（共 {count} 个收件地址，无附件，非送达回执）"
                ),
                format!("mail:account:{id}"),
            )
        }
        _ => return Err(bad("invalid_tool", "不支持的敏感工具")),
    };
    Ok(WritePlan {
        tool_id: tool_id.into(),
        classification: "sensitive_write",
        params,
        summary,
        resource,
    })
}

fn authorize(access: &Access, plan: &WritePlan) -> Result<(), AppError> {
    let spec = spec(&plan.tool_id).ok_or_else(|| bad("invalid_tool", "不支持的敏感工具"))?;
    if access.user_id <= 0 || plan.classification != "sensitive_write" {
        return Err(stale());
    }
    authorize_write(&spec, |p| access.allows(p))?;
    require_enabled(access, &spec)
}

fn file_access(access: &Access) -> FileAccess {
    FileAccess {
        state: access.state.clone(),
        user_id: access.user_id,
        actor: access.actor.clone(),
        role: access.role.clone(),
        ip: access.ip.clone(),
    }
}

pub(super) async fn bind(access: &Access, plan: &mut WritePlan) -> Result<(), AppError> {
    authorize(access, plan)?;
    if plan.params.get("_binding").is_some() {
        return Err(stale());
    }
    let digest = match plan.tool_id.as_str() {
        "certificate.renew" => {
            let id = positive_id(field(&plan.params, "certificate_id")?)?;
            certificate::renewal_binding(&file_access(access), id).await?
        }
        "app.restart" => apps::prepare(access, &plan.params).await?.binding,
        "mail.send" => mail::prepare(&file_access(access), &plan.params).await?.1,
        _ => return Err(bad("invalid_tool", "不支持的敏感工具")),
    };
    plan.params["_binding"] = Value::String(digest);
    Ok(())
}

pub(super) async fn execute(
    access: &Access,
    state: &AppState,
    plan: &WritePlan,
) -> Result<ToolOutcome, AppError> {
    authorize(access, plan)?;
    let approved = plan
        .params
        .get("_binding")
        .and_then(Value::as_str)
        .ok_or_else(stale)?;
    // 同时遵守审批调用方权限和当前数据库角色；不允许角色切换后继续执行旧审批。
    let mut current = crate::hub::user_access(state, access.user_id).await?;
    if current.actor != access.actor || current.role != access.role {
        return Err(stale());
    }
    current.ip.clone_from(&access.ip);
    authorize(&current, plan)?;
    match plan.tool_id.as_str() {
        "certificate.renew" => {
            let id = positive_id(field(&plan.params, "certificate_id")?)?;
            let cert = match certificate::renew_approved(&file_access(&current), id, approved).await
            {
                Ok(cert) => cert,
                Err(error) if error.code() == "certificate_renewal_unverified" => {
                    return Ok(outcome(
                        "unknown",
                        format!("证书 #{id} 已提交续签，未能核实有效期延长，请先检查库存"),
                        vec![],
                        "warning",
                    ));
                }
                // 不把 ACME、OpenSSL 或 Nginx 的原始诊断带进 Bot 历史。
                Err(error) => {
                    return Err(AppError::api(
                        error.status(),
                        error.code(),
                        format!(
                            "证书 #{id} 续签未完成（{}），请检查证书管理记录",
                            error.code()
                        ),
                    ));
                }
            };
            Ok(outcome(
                "succeeded",
                format!("证书 #{id} 已续签，已复核证书与私钥匹配"),
                vec![
                    format!("新到期时间（Unix 秒）：{}", cert.valid_to),
                    format!(
                        "剩余 {} 天，绑定站点 {} 个",
                        cert.days_left,
                        cert.website_ids.len()
                    ),
                ],
                "ok",
            ))
        }
        "app.restart" => apps::restart(&current, &plan.params, approved).await,
        "mail.send" => mail::send(&file_access(&current), &plan.params, approved).await,
        _ => Err(bad("invalid_tool", "不支持的敏感工具")),
    }
}
