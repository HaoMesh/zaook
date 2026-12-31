//! 房间工具只接受业务字段。审批快照在服务端生成，执行时只比较，不重绑。
use super::{
    Access, AppError, AppState, ToolOutcome, ToolSpec, Value, WritePlan, bad, json, outcome, param,
    unavailable_tool,
};
use crate::{
    agents::{merge_queue::MergeApproval, orchestrator::Delivery, store},
    agents_api::runtime,
    hub_common::{encode, sha256_hex},
};

const SEND: &str = "room.message.send";
const HANDOFF: &str = "room.handoff";
const MERGE: &str = "room.merge.approve";
const PREVIEW: &str = "room.merge.preview";

pub(super) fn spec(id: &str) -> Option<ToolSpec> {
    let room = || param("room_id", "string", true, "房间 ID", &[]);
    let content = || {
        param(
            "content",
            "string",
            true,
            "正文（最多 16384 字节，请勿填写凭据）",
            &[],
        )
    };
    let (title, description, permission, parameters) = match id {
        PREVIEW => (
            "预览待合并任务",
            "仅列出最近 12 个待审批或执行中的合并任务编号、房间编号和状态，不读取代码或门禁日志。",
            "agents.read",
            vec![],
        ),
        SEND => (
            "发送房间消息",
            "逐次批准后按原文发布到房间，不触发 @、插话、并行委派或 CLI。",
            "agents.run",
            vec![room(), content()],
        ),
        HANDOFF => (
            "交接给房间成员",
            "批准后向指定成员的 CLI 交接正文与最近房间上下文，仅执行一轮，不自动接力。工作树须干净。",
            "agents.run",
            vec![
                room(),
                param("member_id", "string", true, "接收成员 ID", &[]),
                content(),
            ],
        ),
        MERGE => (
            "批准房间合并",
            "只批准现有待审批任务，锁定源、目标提交及登记门禁；门禁通过才合并。",
            "agents.merge",
            vec![
                room(),
                param("job_id", "string", true, "待审批合并任务 ID", &[]),
            ],
        ),
        _ => return None,
    };
    let read = id == PREVIEW;
    Some(ToolSpec {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        permission: permission.into(),
        connector: "zaook_agent_rooms".into(),
        classification: if read { "read" } else { "sensitive_write" }.into(),
        approval: if read { "never" } else { "always" }.into(),
        parameters,
    })
}

pub(super) async fn preview(access: &Access) -> Result<ToolOutcome, AppError> {
    // 房间是工作台共享资源，与 list_merge_jobs 路由一样使用 agents.read。
    let rows = store::pending_merges(&access.state.db).await?;
    let mut waiting = 0;
    let evidence = rows
        .iter()
        .map(|(room, job, status)| {
            let label = match status.as_str() {
                "awaiting_approval" => {
                    waiting += 1;
                    "待审批"
                }
                "queued" => "已排队",
                "gating" => "门禁中",
                "merging" => "合并中",
                _ => "未知",
            };
            format!("房间 #{room}｜任务 #{job}｜{label}")
        })
        .collect();
    Ok(outcome(
        "succeeded",
        format!(
            "最近待合并任务 {} 个（最多 12 个），其中待审批 {waiting} 个",
            rows.len()
        ),
        evidence,
        "ok",
    ))
}

fn positive(params: &Value, key: &str) -> Result<i64, AppError> {
    params[key]
        .as_str()
        .map(str::trim)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| bad("invalid_input", format!("{key} 必须为正整数编号字符串")))
}

fn stale() -> AppError {
    bad(
        "room_approval_stale",
        "审批版本无效或房间、任务、成员、上下文或提交已变化，请重新申请",
    )
}

/// 执行/审批时按数据库当前角色重新判定，不能沿用登录会话里缓存的旧角色或旧权限。
async fn authorize_live(access: &Access, tool_id: &str) -> Result<(), AppError> {
    let current = crate::hub::user_access(&access.state, access.user_id).await?;
    if current.actor != access.actor || current.role != access.role {
        return Err(stale());
    }
    let spec = spec(tool_id).ok_or_else(|| bad("invalid_tool", "不是房间写入工具"))?;
    if !super::permitted(&spec, |p| current.allows(p)) {
        return Err(AppError::forbidden(
            "tool_forbidden",
            format!("当前角色无权使用工具：{}", spec.title),
        ));
    }
    Ok(())
}

pub(super) fn plan(tool_id: &str, params: &Value) -> Result<WritePlan, AppError> {
    let spec = spec(tool_id)
        .filter(|s| s.classification == "sensitive_write")
        .ok_or_else(|| bad("invalid_tool", "不是房间写入工具"))?;
    let input = params
        .as_object()
        .ok_or_else(|| bad("invalid_input", "房间工具参数必须为对象"))?;
    if input
        .keys()
        .any(|k| k != "_binding" && !spec.parameters.iter().any(|p| p.name == *k))
    {
        return Err(bad("invalid_input", "存在不支持的房间参数"));
    }
    let room = positive(params, "room_id")?;
    let mut canonical = json!({"room_id": room.to_string()});
    let mut resource = format!("room:{room}");
    let mut summary = if tool_id == MERGE {
        let job = positive(params, "job_id")?;
        canonical["job_id"] = json!(job.to_string());
        resource.push_str(&format!(":merge:{job}"));
        format!("批准房间 #{room} 合并任务 #{job}")
    } else {
        let content = params["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| {
                !text.is_empty()
                    && text.len() <= 16384
                    && !text
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            })
            .ok_or_else(|| {
                bad(
                    "invalid_input",
                    "正文须为 1 至 16384 字节的文本，不得含异常控制字符",
                )
            })?;
        canonical["content"] = json!(content);
        let action = if tool_id == HANDOFF {
            let member = positive(params, "member_id")?;
            canonical["member_id"] = json!(member.to_string());
            resource.push_str(&format!(":member:{member}"));
            format!("交接给房间 #{room} 成员 #{member}（含近期上下文，仅一轮）")
        } else {
            format!("发送到房间 #{room}（不派发）")
        };
        format!("{action}，正文 {} 字节，详见审批参数", content.len())
    };
    if let Some(binding) = input.get("_binding") {
        let binding = binding.as_str().ok_or_else(stale)?;
        let (digest, detail) = binding.split_once(':').unwrap_or((binding, ""));
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(stale());
        }
        if tool_id == MERGE {
            let (head, tail) = detail.split_once(':').ok_or_else(stale)?;
            let (base, gate) = tail.split_once(':').ok_or_else(stale)?;
            if ![head, base]
                .iter()
                .all(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
                || !MergeApproval::valid_gate(gate)
            {
                return Err(stale());
            }
            summary.push_str(&format!("，源 {head} → 目标 {base}，门禁 {gate}"));
        } else if binding != digest {
            return Err(stale());
        }
        summary.push_str(&format!("，版本 {}", &digest[..12]));
        canonical["_binding"] = json!(binding);
    }
    Ok(WritePlan {
        tool_id: tool_id.into(),
        classification: "sensitive_write",
        params: canonical,
        summary,
        resource,
    })
}

enum Target {
    Message(Delivery),
    Merge(MergeApproval),
}

impl Target {
    async fn load(state: &AppState, plan: &WritePlan) -> Result<Self, AppError> {
        if !state.modules.is_enabled("agents") || !store::enabled(&state.db).await? {
            return Err(unavailable_tool("Agent 模块或 CLI 工作台未启用"));
        }
        let room = positive(&plan.params, "room_id")?;
        match plan.tool_id.as_str() {
            MERGE => Ok(Self::Merge(
                MergeApproval::load(&state.db, room, positive(&plan.params, "job_id")?).await?,
            )),
            SEND | HANDOFF => {
                let member = (plan.tool_id == HANDOFF)
                    .then(|| positive(&plan.params, "member_id"))
                    .transpose()?;
                Ok(Self::Message(
                    Delivery::load(&state.db, room, member).await?,
                ))
            }
            _ => Err(bad("invalid_tool", "不是房间写入工具")),
        }
    }

    fn binding(&self, owner: i64, plan: &WritePlan) -> Result<String, AppError> {
        // 正文、操作者与目标一并绑定；不得把消息历史、角色提示词或本地路径写进审批。
        let args = (
            owner,
            &plan.tool_id,
            &plan.resource,
            &plan.params["content"],
        );
        match self {
            Self::Message(target) => Ok(sha256_hex(&encode(&(args, target))?)),
            Self::Merge(target) => {
                let digest = sha256_hex(&encode(&(args, target))?);
                Ok(format!(
                    "{digest}:{}:{}:{}",
                    target.head, target.base, target.repo.gate_command
                ))
            }
        }
    }
}

pub(super) async fn bind(access: &Access, write: &mut WritePlan) -> Result<(), AppError> {
    if write.params.get("_binding").is_some() {
        return Err(bad("invalid_input", "不可自行指定审批版本"));
    }
    authorize_live(access, &write.tool_id).await?;
    let target = Target::load(&access.state, write).await?;
    let binding = target.binding(access.user_id, write)?;
    write.params["_binding"] = Value::String(binding);
    *write = plan(&write.tool_id, &write.params)?;
    Ok(())
}

pub(super) async fn execute(
    access: &Access,
    state: &AppState,
    plan: &WritePlan,
) -> Result<ToolOutcome, AppError> {
    let approved = plan.params["_binding"].as_str().ok_or_else(stale)?;
    authorize_live(access, &plan.tool_id).await?;
    let target = Target::load(state, plan).await?;
    if approved != target.binding(access.user_id, plan)? {
        return Err(stale());
    }
    let orch = runtime(state);
    let result = match target {
        Target::Message(target) => {
            let content = plan.params["content"].as_str().ok_or_else(stale)?;
            orch.deliver_approved(state, target, content, Some(access.user_id))
                .await
                .map(|msg| {
                    let action = if plan.tool_id == HANDOFF {
                        "成员已完成一轮交接"
                    } else {
                        "已发布消息"
                    };
                    outcome(
                        "succeeded",
                        format!("房间 #{} {action}，消息 #{}", msg.room_id, msg.id),
                        vec![],
                        "ok",
                    )
                })
        }
        Target::Merge(target) => orch
            .merge_queue()
            .approve_bound(state, target, Some(access.user_id))
            .await
            .map(|job| {
                if job.status == "merged" {
                    outcome(
                        "succeeded",
                        format!("房间 #{} 任务 #{} 门禁通过并已合并", job.room_id, job.id),
                        vec![],
                        "ok",
                    )
                } else {
                    outcome(
                        "failed",
                        format!(
                            "房间 #{} 任务 #{} 未完成合并，请在工作台检查门禁或冲突",
                            job.room_id, job.id
                        ),
                        vec![],
                        "critical",
                    )
                }
            }),
    };
    let success = matches!(&result, Ok(out) if out.status == "succeeded");
    access
        .audit(
            "agent.bot.execute",
            &plan.resource,
            if success { "success" } else { "failure" },
            json!({"tool": plan.tool_id}),
        )
        .await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_inputs_do_not_accept_unapproved_dispatch_or_gate_options() {
        for (tool, input) in [
            (
                MERGE,
                json!({"room_id":"1","job_id":"2","gate_command":"bash scripts/check.sh"}),
            ),
            (MERGE, json!({"room_id":"1","job_id":"0"})),
            (MERGE, json!({"room_id":1,"job_id":"2"})),
            (SEND, json!({"room_id":"1","content":"hi","member_id":"2"})),
            (SEND, json!({"room_id":"1","content":"\u{0000}"})),
            (SEND, json!({"room_id":"1","content":"中".repeat(5462)})),
            (SEND, json!({"room_id":"1","content":"ok","_binding":"x"})),
            (
                HANDOFF,
                json!({"room_id":"1","member_id":"-1","content":"ok"}),
            ),
            (
                HANDOFF,
                json!({"room_id":"1","member_id":"2","content":"   "}),
            ),
            (HANDOFF, json!({"room_id":"1","content":"ok"})),
        ] {
            assert!(plan(tool, &input).is_err(), "{tool}");
        }
        let p = plan(
            HANDOFF,
            &json!({"room_id":" 01 ","member_id":"002","content":"  敏感内容  "}),
        )
        .unwrap();
        assert_eq!(
            p.params,
            json!({"room_id":"1","member_id":"2","content":"敏感内容"})
        );
        assert!(!p.summary.contains("敏感内容"));
        assert_eq!(p.resource, "room:1:member:2");
    }

    #[test]
    fn approval_replay_preserves_exact_commit_pair_and_rejects_extra_gate_flags() {
        let head = "a".repeat(40);
        let base = "b".repeat(40);
        let digest = "c".repeat(64);
        let input = |gate: &str| json!({"room_id":"4","job_id":"2","_binding":format!("{digest}:{head}:{base}:{gate}")});
        let p = plan(MERGE, &input("bash scripts/check.sh")).unwrap();
        assert!(p.summary.contains(&head) && p.summary.contains(&base));
        let replay = plan(MERGE, &p.params).unwrap();
        assert_eq!(
            (p.resource, p.summary, p.params),
            (replay.resource, replay.summary, replay.params)
        );
        for gate in [
            "bash scripts/../x.sh",
            "bash scripts/x.sh;echo",
            "cargo test --config=other",
            "cargo test --manifest-path=/tmp/Cargo.toml",
        ] {
            assert!(plan(MERGE, &input(gate)).is_err());
        }
    }
}
