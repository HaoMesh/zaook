use super::*;

pub(super) fn tool_arguments_hash(
    plan: &tooling::WritePlan,
    bot_id: i64,
    run_id: i64,
    revision: i64,
) -> Result<String, AppError> {
    Ok(sha256_hex(&encode(&(
        "tool-v2",
        &plan.tool_id,
        &plan.params,
        bot_id,
        run_id,
        plan.classification,
        revision,
    ))?))
}

pub(super) fn record_gate(
    conn: &Connection,
    user_id: i64,
    run: &mut Run,
    tool_id: &str,
    hash: &str,
    gate: &GateDecision,
) -> Result<(), AppError> {
    let at = now_unix();
    conn.execute("INSERT INTO tool_gate_decisions(user_id,bot_id,run_id,tool_id,rule_id,decision,decided_by,arguments_hash,created_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![user_id,run.bot_id,run.id,tool_id,gate.rule_id,gate.decision,gate.decided_by,hash,at])?;
    run.events.push(RunEvent {
        kind: "tool_gate".into(),
        detail: clip(&gate.detail, MAX_DETAIL),
        at,
        tool_id: tool_id.into(),
        status: Some(gate.decision.into()),
        decided_by: Some(gate.decided_by.into()),
        rule_id: gate.rule_id,
    });
    Ok(())
}

pub(super) fn human_decision(
    conn: &Connection,
    user_id: i64,
    run: &mut Run,
    approval: &ApprovalRow,
    approved: bool,
) -> Result<(), AppError> {
    let rule_id = run
        .events
        .iter()
        .rev()
        .find(|e| e.kind == "tool_gate" && e.tool_id == approval.tool_id)
        .and_then(|e| e.rule_id);
    record_gate(
        conn,
        user_id,
        run,
        &approval.tool_id,
        &approval.arguments_hash,
        &GateDecision::human(approved, rule_id),
    )
}

pub(super) fn recheck(
    conn: &Connection,
    user_id: i64,
    plan: &tooling::WritePlan,
    bot_id: i64,
    run_id: i64,
    hash: &str,
) -> Result<Option<GateDecision>, AppError> {
    let current = tool_arguments_hash(plan, bot_id, run_id, intercept::revision(conn, user_id)?)?;
    let spec = tooling::find(&plan.tool_id).ok_or_else(stale_approval)?;
    let gate = intercept::evaluate(
        &spec,
        &intercept::load_rules(conn, user_id)?,
        &plan.tool_id,
        &plan.params,
    );
    if gate.decision == "deny" {
        return Ok(Some(gate));
    }
    Ok((current != hash).then(|| {
        GateDecision::system_deny("审批参数或拦截规则已变更，本次审批已失效，请重新发起。")
    }))
}

/// An approval claim and its asynchronous dispatch are distinct. Recheck after
/// the worker reloads its access, before handing any write to the broker.
pub(super) async fn dispatch_guard(
    access: &Access,
    bot: &Bot,
    run: &mut Run,
    call_id: i64,
    plan: tooling::WritePlan,
    hash: String,
) -> Result<Option<tooling::WritePlan>, AppError> {
    let user_id = access.user_id;
    let bot_id = bot.id;
    let run_id = run.id;
    let limit = usize::try_from(bot.max_tool_calls).unwrap_or(0);
    let over_budget = run.tool_calls.len() > limit;
    let mut snapshot = run.clone();
    let result = access
        .state
        .db
        .with_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            if !run_is_active(&tx, run_id)? {
                return Err(cancelled_error());
            }
            let block = if over_budget {
                Some(GateDecision::system_deny("工具调用超出当前上限"))
            } else {
                recheck(&tx, user_id, &plan, bot_id, run_id, &hash)?
            };
            let Some(gate) = block else {
                return Ok(Ok(plan));
            };
            let now = now_unix();
            record_gate(&tx, user_id, &mut snapshot, &plan.tool_id, &hash, &gate)?;
            update_tool_call(&tx, call_id, "denied", &gate.detail, "", &[], now)?;
            if over_budget {
                stop_for_budget(&mut snapshot, limit);
            } else {
                snapshot.status = "needs_attention".into();
                snapshot.finished_at = Some(now);
                append_output(&mut snapshot, &gate.detail);
            }
            save_run(&tx, &snapshot, Some(now))?;
            tx.commit()?;
            Ok(Err(snapshot))
        })
        .await?;
    match result {
        Ok(plan) => Ok(Some(plan)),
        Err(stopped) => {
            *run = stopped;
            after_run_finished(&access.state, bot, run).await;
            Ok(None)
        }
    }
}
