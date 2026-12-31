use super::{
    AppError, FileAccess, ToolOutcome, Value, field, invalid, outcome, positive_id, stale,
};
use crate::{
    api::mailagg::{enqueue_message, require_send},
    mailagg::{
        model::{self, SendInput},
        outbox,
    },
};

pub(super) fn addresses(raw: &str) -> Result<String, AppError> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    // 只接受邮箱地址，禁止显示名、空地址和隐含的第二个信封地址。
    if raw.len() > 16_384
        || raw.split([',', ';']).any(|s| {
            let addr = s.trim();
            !model::valid_email(addr)
                || addr.parse::<lettre::Address>().is_err()
                || !addr.is_ascii()
                || addr.contains(['<', '>', '"', '\\'])
        })
    {
        return Err(invalid(
            "请填写有效邮箱地址，多个地址用逗号分隔，不含显示名",
        ));
    }
    model::validate_addr_list(raw)
}

pub(super) fn recipient_count(params: &Value) -> Result<usize, AppError> {
    let mut count = 0;
    for name in ["to_addrs", "cc_addrs", "bcc_addrs"] {
        let value = field(params, name)?;
        if !value.is_empty() {
            count += value.split(',').count();
        }
    }
    if count > 50 {
        return Err(invalid("收件、抄送和密送地址总计不能超过 50 个"));
    }
    Ok(count)
}

pub(super) fn validate_text(name: &str, raw: &str) -> Result<(), AppError> {
    if name == "subject" && raw.chars().count() > 512 {
        return Err(invalid("邮件主题不能超过 512 个字符"));
    }
    if raw.len() > 64 * 1024
        || raw.chars().any(|c| {
            c.is_control() && !matches!(c, '\t' | '\n' | '\r')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err(invalid("邮件内容超过 64 KiB 或含不可显示的控制字符"));
    }
    Ok(())
}

pub(super) async fn prepare(
    access: &FileAccess,
    params: &Value,
) -> Result<(SendInput, String), AppError> {
    require_send(access)?;
    let input = SendInput {
        account_id: positive_id(field(params, "account_id")?)?,
        to_addrs: field(params, "to_addrs")?.into(),
        cc_addrs: field(params, "cc_addrs")?.into(),
        bcc_addrs: field(params, "bcc_addrs")?.into(),
        subject: field(params, "subject")?.into(),
        body_text: field(params, "body_text")?.into(),
        attachments_json: "[]".into(),
        ..Default::default()
    };
    input.validate()?;
    let account = access
        .state
        .mail_worker
        .service
        .store
        .get_account(input.account_id)
        .await?
        .filter(|a| a.enabled && !a.smtp_host.is_empty())
        .ok_or_else(|| invalid("发件账号不存在、未启用或未配置 SMTP"))?;
    let binding = outbox::approval_binding(access.user_id, &account, &input);
    Ok((input, binding))
}

pub(super) async fn send(
    access: &FileAccess,
    params: &Value,
    approved: &str,
) -> Result<ToolOutcome, AppError> {
    let (mut input, binding) = prepare(access, params).await?;
    if approved != binding {
        return Err(stale());
    }
    input.idempotency_key = outbox::approval_key(access.user_id, &binding);
    let item = enqueue_message(access, &input).await?;
    let evidence = vec![format!("发件队列 #{}，账号 #{}", item.id, input.account_id)];
    let store = &access.state.mail_worker.service.store;
    let draft = match item.draft_id {
        Some(id) => store.get_draft(id).await.ok().flatten(),
        None => None,
    };
    let matches = draft.is_some_and(|d| {
        d.account_id == input.account_id
            && d.to_addrs == input.to_addrs
            && d.cc_addrs == input.cc_addrs
            && d.bcc_addrs == input.bcc_addrs
            && d.subject == input.subject
            && d.body_text == input.body_text
            && d.attachments_json == "[]"
    });
    Ok(match store.get_outbox_item(item.id).await {
        Ok(Some(row))
            if matches
                && row.status == "queued"
                && row.account_id == input.account_id
                && row.draft_id == item.draft_id
                && row.idempotency_key == input.idempotency_key
                && row.attachments_json == "[]" =>
        {
            outcome(
                "succeeded",
                format!(
                    "邮件已加入发送队列 #{}，尚未确认送达；请在发件队列查看结果",
                    item.id
                ),
                evidence,
                "ok",
            )
        }
        Ok(Some(row)) if matches!(row.status.as_str(), "canceled" | "failed") => outcome(
            "failed",
            "邮件已入队但已取消或发送失败，请查看发件队列",
            evidence,
            "critical",
        ),
        _ => outcome(
            "unknown",
            "邮件已提交，暂未核实队列状态或送达结果，请先查阅发件队列，勿重复提交",
            evidence,
            "warning",
        ),
    })
}
