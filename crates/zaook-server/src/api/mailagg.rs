//! 聚合邮箱 REST API：`/api/v1/mail/...`，与现有本机邮局 `/mail`、`/mail/domains`、`/mail/mailboxes` 共存。
//!
//! 复用 `FileAccess`（会话 + CSRF 校验）、`auth::has_permission` 与 `audit::write_audit`；
//! 虚拟与真实后端共用同一套路由与契约。

use std::time::Instant;

use axum::{
    Json, Router,
    extract::{Path, Query},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, FileAccess, json_body},
    audit::write_audit,
    auth::has_permission,
    error::AppError,
    mailagg::{
        self, MailService,
        model::{
            Account, AccountInput, AttachmentRef, Draft, DraftInput, FlagsInput, MessageDetail,
            MessageItem, MessageQuery, OutboxItem, Paged, ProviderPreset, SendInput, TestResult,
            UploadsInput, forbidden, invalid, not_found, sanitize_filename,
        },
        outbox, providers, sync,
    },
};

type Reply<T = Value> = Result<Json<ApiResponse<T>>, AppError>;

const FILENAME_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b'/')
    .add(b'\\')
    .add(b'"')
    .add(b';')
    .add(b'%')
    .add(b' ');

pub(crate) fn routes() -> Router<AppState> {
    let mut router = Router::new()
        .route("/mail/providers", get(providers_list))
        .route("/mail/accounts", get(list_accounts).post(create_account))
        .route(
            "/mail/accounts/{id}",
            put(update_account).delete(delete_account),
        )
        .route("/mail/accounts/{id}/test", post(test_account))
        .route("/mail/accounts/{id}/sync", post(sync_account))
        .route("/mail/folders", get(list_folders))
        .route("/mail/messages", get(list_messages))
        .route("/mail/messages/{id}", get(get_message))
        .route("/mail/messages/{id}/flags", post(set_message_flags))
        .route("/mail/messages/{id}", delete(delete_message))
        .route("/mail/attachments/{id}", get(download_attachment))
        .route("/mail/uploads", post(upload_attachments))
        .route("/mail/uploads/{token}", get(download_upload))
        .route("/mail/drafts", get(list_drafts).post(create_draft))
        .route("/mail/drafts/{id}", put(update_draft).delete(delete_draft))
        .route("/mail/send", post(send_message))
        .route("/mail/outbox", get(list_outbox))
        .route("/mail/outbox/{id}/cancel", post(cancel_outbox))
        .route("/mail/outbox/{id}/retry", post(retry_outbox));
    if mailagg::fixtures_enabled() {
        router = router.route("/mail/fixtures/reset", post(reset_fixtures));
    }
    router
}

fn require_read(access: &FileAccess) -> Result<(), AppError> {
    if has_permission(&access.role, "mail.read") {
        Ok(())
    } else {
        Err(forbidden("mail_forbidden", "缺少 mail.read 权限"))
    }
}

fn require_write(access: &FileAccess) -> Result<(), AppError> {
    if has_permission(&access.role, "mail.write") || has_permission(&access.role, "mail.manage") {
        Ok(())
    } else {
        Err(forbidden("mail_forbidden", "缺少邮件写入权限"))
    }
}

pub(crate) fn require_send(access: &FileAccess) -> Result<(), AppError> {
    if has_permission(&access.role, "mail.send") || has_permission(&access.role, "mail.manage") {
        Ok(())
    } else {
        Err(forbidden("mail_forbidden", "缺少邮件发送权限"))
    }
}

fn require_manage(access: &FileAccess) -> Result<(), AppError> {
    if has_permission(&access.role, "mail.manage") {
        Ok(())
    } else {
        Err(forbidden("mail_forbidden", "缺少 mail.manage 权限"))
    }
}

fn service(access: &FileAccess) -> &MailService {
    &access.state.mail_worker.service
}

async fn audited<T: Send + 'static>(
    access: &FileAccess,
    action: &'static str,
    target: &str,
    detail: Value,
    job: impl Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    let started = Instant::now();
    let result = job.await;
    let mut detail = detail;
    let status = match &result {
        Ok(_) => "success",
        Err(err) => {
            detail["code"] = json!(err.code());
            "failure"
        }
    };
    if let Err(e) = write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        action,
        target,
        status,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await
    {
        tracing::warn!(code = e.code(), action, "failed to audit mailagg request");
    }
    result
}

#[derive(Serialize)]
pub struct ProvidersData {
    items: Vec<ProviderPreset>,
    fixtures: bool,
    undo_window_sec: i64,
    default_sync_interval_sec: i64,
}

#[derive(Serialize)]
pub struct AccountsData {
    items: Vec<Account>,
    fixtures: bool,
}

#[derive(Serialize)]
pub struct FoldersData {
    items: Vec<mailagg::model::Folder>,
}

#[derive(Serialize)]
pub struct UploadsData {
    pub items: Vec<AttachmentRef>,
}

#[derive(Serialize)]
pub struct DraftsData {
    items: Vec<Draft>,
}

#[derive(Serialize)]
pub struct OutboxData {
    items: Vec<OutboxItem>,
}

#[derive(Serialize)]
pub struct OkData {
    ok: bool,
    fixtures: bool,
}

pub async fn providers_list(access: FileAccess) -> Reply<ProvidersData> {
    require_read(&access)?;
    Ok(Json(ApiResponse {
        data: ProvidersData {
            items: providers::PROVIDERS.to_vec(),
            fixtures: mailagg::fixtures_enabled(),
            undo_window_sec: mailagg::UNDO_WINDOW_SEC,
            default_sync_interval_sec: mailagg::DEFAULT_SYNC_INTERVAL_SEC,
        },
    }))
}

pub async fn reset_fixtures(access: FileAccess) -> Result<Json<ApiResponse<OkData>>, AppError> {
    require_manage(&access)?;
    if !mailagg::fixtures_enabled() {
        return Err(mailagg::fixtures_forbidden());
    }
    let svc = service(&access);
    let Some(backend) = mailagg::fixture_backend() else {
        return Err(mailagg::fixtures_forbidden());
    };
    audited(
        &access,
        "mail.fixtures_reset",
        "fixtures",
        json!({}),
        async move {
            mailagg::fixtures::seed_fixtures(&svc.store, backend).await?;
            Ok(Json(ApiResponse {
                data: OkData {
                    ok: true,
                    fixtures: true,
                },
            }))
        },
    )
    .await
}

pub async fn list_accounts(access: FileAccess) -> Reply<AccountsData> {
    require_read(&access)?;
    let svc = service(&access);
    let items = svc.store.account_dtos().await?;
    Ok(Json(ApiResponse {
        data: AccountsData {
            items,
            fixtures: svc.fixtures,
        },
    }))
}

pub async fn create_account(
    access: FileAccess,
    payload: Result<Json<AccountInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<Account>>, AppError> {
    require_manage(&access)?;
    let mut input = json_body(payload)?;
    input.validate()?;
    if input.password.is_empty() && !mailagg::fixtures_enabled() {
        return Err(invalid(
            "mail_password_required",
            "创建账号必须填写授权码或密码",
        ));
    }
    let svc = service(&access);
    let enc = svc.secrets.encrypt(&input.password)?;
    let email = input.email.clone();
    let name = input.name.clone();
    let provider = input.provider.clone();
    input.password.clear();
    let worker = &access.state.mail_worker;
    audited(
        &access,
        "mail.account_create",
        &email,
        json!({"name": name, "provider": provider}),
        async move {
            let row = svc.store.create_account(&input, &enc).await?;
            worker.kick();
            Ok(Json(ApiResponse { data: row.to_dto() }))
        },
    )
    .await
}

pub async fn update_account(
    access: FileAccess,
    Path(id): Path<i64>,
    payload: Result<Json<AccountInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<Account>>, AppError> {
    require_manage(&access)?;
    let mut input = json_body(payload)?;
    input.validate()?;
    let svc = service(&access);
    let enc = if input.password.is_empty() {
        None
    } else {
        Some(svc.secrets.encrypt(&input.password)?)
    };
    let email = input.email.clone();
    input.password.clear();
    let worker = &access.state.mail_worker;
    audited(
        &access,
        "mail.account_update",
        &id.to_string(),
        json!({"email": email}),
        async move {
            let row = svc.store.update_account(id, &input, enc.as_deref()).await?;
            worker.kick();
            Ok(Json(ApiResponse { data: row.to_dto() }))
        },
    )
    .await
}

pub async fn delete_account(access: FileAccess, Path(id): Path<i64>) -> Reply<OkData> {
    require_manage(&access)?;
    let svc = service(&access);
    audited(
        &access,
        "mail.account_delete",
        &id.to_string(),
        json!({}),
        async move {
            if !svc.store.delete_account(id).await? {
                return Err(not_found("mail_account_not_found", "账号不存在"));
            }
            Ok(Json(ApiResponse {
                data: OkData {
                    ok: true,
                    fixtures: svc.fixtures,
                },
            }))
        },
    )
    .await
}

pub async fn test_account(
    access: FileAccess,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<TestResult>>, AppError> {
    require_manage(&access)?;
    let svc = service(&access);
    audited(
        &access,
        "mail.account_test",
        &id.to_string(),
        json!({}),
        async move {
            let account = svc
                .store
                .get_account(id)
                .await?
                .ok_or_else(|| not_found("mail_account_not_found", "账号不存在"))?;
            let result = svc.backend.test_connection(&account).await?;
            Ok(Json(ApiResponse { data: result }))
        },
    )
    .await
}

pub async fn sync_account(access: FileAccess, Path(id): Path<i64>) -> Reply<OkData> {
    require_manage(&access)?;
    let svc = service(&access);
    let fixtures = svc.fixtures;
    audited(
        &access,
        "mail.account_sync",
        &id.to_string(),
        json!({}),
        async move {
            sync::sync_account(svc, id).await?;
            Ok(Json(ApiResponse {
                data: OkData { ok: true, fixtures },
            }))
        },
    )
    .await
}

pub async fn list_folders(
    access: FileAccess,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Reply<FoldersData> {
    require_read(&access)?;
    let svc = service(&access);
    let account_id = query
        .get("account_id")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let items = svc.store.list_folders(account_id).await?;
    Ok(Json(ApiResponse {
        data: FoldersData { items },
    }))
}

pub async fn list_messages(
    access: FileAccess,
    Query(query): Query<MessageQuery>,
) -> Reply<Paged<MessageItem>> {
    require_read(&access)?;
    let svc = service(&access);
    let data = svc.store.list_messages(&query).await?;
    Ok(Json(ApiResponse { data }))
}

pub async fn get_message(
    access: FileAccess,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<MessageDetail>>, AppError> {
    require_read(&access)?;
    let svc = service(&access);
    let detail = sync::message_detail(svc, id).await?;
    Ok(Json(ApiResponse { data: detail }))
}

pub async fn set_message_flags(
    access: FileAccess,
    Path(id): Path<i64>,
    payload: Result<Json<FlagsInput>, axum::extract::rejection::JsonRejection>,
) -> Reply<OkData> {
    require_write(&access)?;
    let input = json_body(payload)?;
    let svc = service(&access);
    let fixtures = svc.fixtures;
    audited(
        &access,
        "mail.message_flags",
        &id.to_string(),
        json!({"seen": input.seen, "flagged": input.flagged}),
        async move {
            sync::update_message_flags(svc, id, input.seen, input.flagged).await?;
            Ok(Json(ApiResponse {
                data: OkData { ok: true, fixtures },
            }))
        },
    )
    .await
}

pub async fn delete_message(access: FileAccess, Path(id): Path<i64>) -> Reply<OkData> {
    require_write(&access)?;
    let svc = service(&access);
    let fixtures = svc.fixtures;
    audited(
        &access,
        "mail.message_delete",
        &id.to_string(),
        json!({}),
        async move {
            sync::delete_message(svc, id).await?;
            Ok(Json(ApiResponse {
                data: OkData { ok: true, fixtures },
            }))
        },
    )
    .await
}

pub async fn download_attachment(
    access: FileAccess,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    require_read(&access)?;
    let svc = service(&access);
    let Some((meta, data)) = svc.store.get_attachment(id).await? else {
        return Err(not_found("mail_attachment_not_found", "附件不存在"));
    };
    let safe = sanitize_filename(&meta.filename);
    let ascii = safe.chars().filter(|c| c.is_ascii()).collect::<String>();
    let fallback = if ascii.is_empty() {
        "attachment".to_string()
    } else {
        ascii
    };
    let encoded = utf8_percent_encode(&safe, FILENAME_ENCODE_SET).to_string();
    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        fallback.replace('"', ""),
        encoded
    );
    let mime = if meta.mime.contains('/') {
        &meta.mime
    } else {
        "application/octet-stream"
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition)
            .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"attachment\"")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((headers, data).into_response())
}

/// 上传写信附件；base64 解码后写入本地缓存，返回可写入 drafts/outbox 的引用。
pub async fn upload_attachments(
    access: FileAccess,
    payload: Result<Json<UploadsInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<UploadsData>>, AppError> {
    require_write(&access)?;
    let input = json_body(payload)?;
    if input.files.is_empty() || input.files.len() > 10 {
        return Err(invalid(
            "mail_invalid_attachments",
            "一次最多上传 10 个附件",
        ));
    }
    let svc = service(&access);
    audited(
        &access,
        "mail.attachment_upload",
        "uploads",
        json!({"count": input.files.len()}),
        async move {
            let mut items = Vec::with_capacity(input.files.len());
            for file in &input.files {
                use base64::Engine as _;
                let data = base64::engine::general_purpose::STANDARD
                    .decode(file.data_base64.trim())
                    .map_err(|_| {
                        invalid("mail_invalid_attachments", "附件内容不是合法的 base64")
                    })?;
                if data.is_empty() || data.len() > crate::mailagg::MAX_ATTACHMENT_BYTES {
                    return Err(invalid(
                        "mail_attachment_too_large",
                        "附件需非空且不超过 20 MiB",
                    ));
                }
                items.push(
                    svc.store
                        .save_upload(&file.filename, &file.mime, &data)
                        .await?,
                );
            }
            Ok(Json(ApiResponse {
                data: UploadsData { items },
            }))
        },
    )
    .await
}

/// 下载已上传附件（草稿 / 发送队列引用）。
pub async fn download_upload(
    access: FileAccess,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    require_read(&access)?;
    let svc = service(&access);
    let Some((meta, data)) = svc.store.get_upload(&token).await? else {
        return Err(not_found("mail_upload_not_found", "附件不存在或已过期"));
    };
    let safe = sanitize_filename(&meta.filename);
    let ascii = safe.chars().filter(|c| c.is_ascii()).collect::<String>();
    let fallback = if ascii.is_empty() {
        "attachment".to_string()
    } else {
        ascii
    };
    let encoded = utf8_percent_encode(&safe, FILENAME_ENCODE_SET).to_string();
    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        fallback.replace('"', ""),
        encoded
    );
    let mime = if meta.mime.contains('/') {
        &meta.mime
    } else {
        "application/octet-stream"
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition)
            .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"attachment\"")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((headers, data).into_response())
}

pub async fn list_drafts(
    access: FileAccess,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Reply<DraftsData> {
    require_read(&access)?;
    let svc = service(&access);
    let account_id = query
        .get("account_id")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let items = svc.store.list_drafts(account_id).await?;
    Ok(Json(ApiResponse {
        data: DraftsData { items },
    }))
}

pub async fn create_draft(
    access: FileAccess,
    payload: Result<Json<DraftInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<Draft>>, AppError> {
    require_write(&access)?;
    let mut input = json_body(payload)?;
    input.validate()?;
    let svc = service(&access);
    input.attachments_json = svc
        .store
        .canonicalize_attachment_refs(&input.attachments_json)
        .await?;
    let account_id = input.account_id;
    audited(
        &access,
        "mail.draft_create",
        &account_id.to_string(),
        json!({}),
        async move {
            let draft = svc.store.create_draft(&input).await?;
            Ok(Json(ApiResponse { data: draft }))
        },
    )
    .await
}

pub async fn update_draft(
    access: FileAccess,
    Path(id): Path<i64>,
    payload: Result<Json<DraftInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<Draft>>, AppError> {
    require_write(&access)?;
    let mut input = json_body(payload)?;
    input.validate()?;
    let svc = service(&access);
    input.attachments_json = svc
        .store
        .canonicalize_attachment_refs(&input.attachments_json)
        .await?;
    audited(
        &access,
        "mail.draft_update",
        &id.to_string(),
        json!({}),
        async move {
            let draft = svc.store.update_draft(id, &input).await?;
            Ok(Json(ApiResponse { data: draft }))
        },
    )
    .await
}

pub async fn delete_draft(access: FileAccess, Path(id): Path<i64>) -> Reply<OkData> {
    require_write(&access)?;
    let svc = service(&access);
    let fixtures = svc.fixtures;
    audited(
        &access,
        "mail.draft_delete",
        &id.to_string(),
        json!({}),
        async move {
            if !svc.store.delete_draft(id).await? {
                return Err(not_found("mail_draft_not_found", "草稿不存在"));
            }
            Ok(Json(ApiResponse {
                data: OkData { ok: true, fixtures },
            }))
        },
    )
    .await
}

pub async fn send_message(
    access: FileAccess,
    payload: Result<Json<SendInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ApiResponse<OutboxItem>>, AppError> {
    require_send(&access)?;
    let input = json_body(payload)?;
    if outbox::is_approval_key(input.idempotency_key.trim()) {
        return Err(invalid(
            "mail_invalid_idempotency",
            "该幂等键前缀由系统保留",
        ));
    }
    let data = enqueue_message(&access, &input).await?;
    Ok(Json(ApiResponse { data }))
}

pub(crate) async fn enqueue_message(
    access: &FileAccess,
    input: &SendInput,
) -> Result<OutboxItem, AppError> {
    input.validate()?;
    let worker = &access.state.mail_worker;
    // 工具的键包含审批指纹，普通客户端的键也可能含任意文本，均不记入审计。
    audited(
        access,
        "mail.send",
        &input.account_id.to_string(),
        json!({"approved_tool": outbox::is_approval_key(&input.idempotency_key)}),
        async {
            let item = outbox::enqueue(service(access), input).await?;
            worker.kick();
            Ok(item)
        },
    )
    .await
}

pub async fn list_outbox(
    access: FileAccess,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Reply<OutboxData> {
    require_read(&access)?;
    let svc = service(&access);
    let account_id = query
        .get("account_id")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let items = svc.store.list_outbox(account_id).await?;
    Ok(Json(ApiResponse {
        data: OutboxData { items },
    }))
}

pub async fn cancel_outbox(
    access: FileAccess,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<OutboxItem>>, AppError> {
    require_send(&access)?;
    let svc = service(&access);
    audited(
        &access,
        "mail.outbox_cancel",
        &id.to_string(),
        json!({}),
        async move {
            let item = outbox::cancel(svc, id).await?;
            Ok(Json(ApiResponse { data: item }))
        },
    )
    .await
}

pub async fn retry_outbox(
    access: FileAccess,
    Path(id): Path<i64>,
) -> Result<Json<ApiResponse<OutboxItem>>, AppError> {
    require_send(&access)?;
    let svc = service(&access);
    let worker = &access.state.mail_worker;
    audited(
        &access,
        "mail.outbox_retry",
        &id.to_string(),
        json!({}),
        async move {
            let item = outbox::retry(svc, id).await?;
            worker.kick();
            Ok(Json(ApiResponse { data: item }))
        },
    )
    .await
}
