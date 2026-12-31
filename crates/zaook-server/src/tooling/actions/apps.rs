use std::time::Duration;

use super::{
    Access, AppError, ToolOutcome, Value, field, invalid, outcome, stale, unavailable_tool,
};
use crate::{
    apps::{
        apt, docker,
        model::{AppAction, ApplyPlanRequest, PlanRequest, PlanView},
    },
    db::AppInstanceRow,
    hub_common::{encode, sha256_hex},
    resource_scope::check_resource_access,
};

#[derive(Clone, Copy)]
pub(super) enum Target {
    Apt(&'static apt::Recipe),
    Docker(&'static docker::DockerRecipe),
}

pub(super) fn target(app_id: &str, variant: &str) -> Result<Target, AppError> {
    match variant {
        "apt" => apt::recipe_from_app_id(app_id)
            .filter(|r| r.service.is_some())
            .map(Target::Apt),
        "docker" => docker::recipe_for_app(app_id).map(Target::Docker),
        _ => None,
    }
    .ok_or_else(|| invalid("应用或部署方案不支持重启，请指定应用中心中的系统或 Docker 配方"))
}

impl Target {
    pub(super) fn instance_id(self) -> String {
        match self {
            Self::Apt(recipe) => apt::instance_id(recipe),
            Self::Docker(recipe) => docker::instance_id(recipe),
        }
    }

    async fn authorize(self, access: &Access) -> Result<(), AppError> {
        let (module, permission, kind, resource) = match self {
            Self::Apt(recipe) => {
                let unit = recipe
                    .service
                    .ok_or_else(|| invalid("应用未声明系统服务"))?;
                (
                    "ops",
                    "services.manage",
                    "service",
                    format!("{unit}.service"),
                )
            }
            Self::Docker(recipe) => (
                "docker",
                "docker.manage",
                "docker",
                docker::project_name(recipe),
            ),
        };
        if !access.allows(permission) {
            return Err(AppError::forbidden(
                "tool_forbidden",
                format!("缺少 {permission} 权限"),
            ));
        }
        if !access.state.modules.is_enabled(module) {
            return Err(unavailable_tool("应用对应的管理模块未启用"));
        }
        check_resource_access(
            &access.state.db,
            access.user_id,
            &access.role,
            kind,
            &resource,
            "manage",
        )
        .await
    }

    fn running(self) -> Result<bool, String> {
        match self {
            Self::Apt(recipe) => {
                let probe = apt::probe_one(recipe);
                Ok(probe.installed && probe.service_active)
            }
            Self::Docker(recipe) => docker::probe_instance(recipe).map(|p| p.deployed && p.running),
        }
    }
}

pub(super) struct Prepared {
    pub(super) binding: String,
    target: Target,
    plan: PlanView,
}

// 每次创建计划都有新的 ID 和过期时间，不纳入审批版本。摘要、实例版本和
// 部署配置必须一致，避免同名应用重新安装或切换部署方案后复用旧审批。
fn binding(user_id: i64, plan: &PlanView, row: &AppInstanceRow) -> Result<String, AppError> {
    Ok(sha256_hex(&encode(&(
        user_id,
        &plan.digest,
        &plan.app_id,
        &plan.variant_id,
        &plan.steps,
        &plan.warnings,
        plan.risk,
        &row.id,
        &row.version,
        row.created_at,
        row.updated_at,
        sha256_hex(&row.config_json),
    ))?))
}

pub(super) async fn prepare(access: &Access, params: &Value) -> Result<Prepared, AppError> {
    let app = field(params, "app_id")?;
    let variant = field(params, "variant_id")?;
    let target = target(app, variant)?;
    target.authorize(access).await?;
    let state = &access.state;
    let instance = target.instance_id();
    let rows = state.db.list_app_instances().await?;
    let row = rows
        .iter()
        .find(|r| {
            r.id == instance
                && r.ownership == "managed"
                && r.variant_id == variant
                && r.driver == variant
                && (r.app_id == app || r.app_id == instance)
        })
        .ok_or_else(|| invalid("未找到对应部署方案的托管应用实例"))?;
    let plan = state
        .apps
        .create_plan(
            state,
            &access.actor,
            PlanRequest {
                app_id: app.into(),
                variant_id: Some(variant.into()),
                action: AppAction::Restart,
                parameters: Value::Null,
            },
        )
        .await?;
    if plan.action != AppAction::Restart
        || plan.app_id != app
        || plan.variant_id != variant
        || plan.driver.as_str() != variant
        || !plan.executable
        || !plan.conflicts.is_empty()
    {
        return Err(invalid(
            "应用重启计划存在冲突或前置条件不满足，请在应用中心检查",
        ));
    }
    Ok(Prepared {
        binding: binding(access.user_id, &plan, row)?,
        plan,
        target,
    })
}

pub(super) async fn restart(
    access: &Access,
    params: &Value,
    approved: &str,
) -> Result<ToolOutcome, AppError> {
    let Prepared {
        binding,
        target,
        plan,
    } = prepare(access, params).await?;
    if approved != binding {
        return Err(stale());
    }
    let state = &access.state;
    target.authorize(access).await?;
    let operation = state
        .apps
        .apply_plan(
            state,
            &access.actor,
            &access.ip,
            &plan.plan_id,
            None,
            ApplyPlanRequest {
                digest: plan.digest,
                confirmed: true,
            },
        )
        .await?;
    let evidence = vec![
        format!("应用操作：{}", operation.operation_id),
        format!("任务：{}", operation.task_id),
    ];
    // apply 仅表示后台任务已创建；只有原操作成功且重新探测到运行态才报告成功。
    let verification = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let op = state
                .apps
                .get_operation(state, &operation.operation_id)
                .await
                .ok()?;
            if op.plan_id != plan.plan_id
                || op.app_id != plan.app_id
                || op.variant_id != plan.variant_id
                || op.actor != access.actor
                || op.action != AppAction::Restart.as_str()
            {
                return None;
            }
            match op.state.as_str() {
                "queued" | "running" | "verifying" => {
                    tokio::time::sleep(Duration::from_millis(500)).await
                }
                "succeeded" => {
                    return tokio::task::spawn_blocking(move || target.running())
                        .await
                        .ok()?
                        .ok();
                }
                "failed" | "cancelled" => return Some(false),
                _ => return None,
            }
        }
    })
    .await;
    Ok(match verification {
        Ok(Some(true)) => outcome(
            "succeeded",
            format!(
                "应用 {}（{}）重启完成，已复核运行状态",
                plan.app_id, plan.variant_id
            ),
            evidence,
            "ok",
        ),
        Ok(Some(false)) => outcome(
            "failed",
            "应用重启失败或复核未达到运行状态，请检查应用中心操作记录",
            evidence,
            "critical",
        ),
        _ => outcome(
            "unknown",
            "应用重启已提交，尚未确认运行状态，请先查看任务结果，勿重复提交",
            evidence,
            "warning",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::model::{DriverKind, RiskLevel};

    #[test]
    fn rebuilt_plan_ignores_volatile_fields_but_rejects_reinstalled_instances() {
        let mut row = AppInstanceRow {
            id: "sys:nginx:default".into(),
            app_id: "sys.nginx".into(),
            variant_id: "apt".into(),
            driver: "apt".into(),
            ownership: "managed".into(),
            display_name: "Nginx".into(),
            version: "1.24".into(),
            config_json: "{}".into(),
            created_at: 10,
            updated_at: 10,
        };
        let mut plan = PlanView {
            plan_id: "first".into(),
            app_id: row.app_id.clone(),
            variant_id: row.variant_id.clone(),
            driver: DriverKind::Apt,
            action: AppAction::Restart,
            executable: true,
            risk: RiskLevel::High,
            expires_at: 100,
            expires_in: 10,
            steps: vec!["重启".into()],
            warnings: vec![],
            conflicts: vec![],
            digest: "active".into(),
            parameters: Value::Null,
        };
        let approved = binding(1, &plan, &row).unwrap();
        plan.plan_id = "second".into();
        plan.expires_at += 60;
        plan.expires_in += 30;
        assert_eq!(approved, binding(1, &plan, &row).unwrap());
        assert_ne!(approved, binding(2, &plan, &row).unwrap());
        row.created_at += 1;
        assert_ne!(approved, binding(1, &plan, &row).unwrap());
        row.created_at -= 1;
        plan.digest = "stopped".into();
        assert_ne!(approved, binding(1, &plan, &row).unwrap());
    }
}
