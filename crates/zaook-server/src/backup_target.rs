//! 远程备份目标（S3 / WebDAV）管理、连通性测试、归档上传与远程拉取。
//!
//! 凭据使用 [`crate::secret::SecretStore`] 加密存储于 `backup_targets.secret_enc`，
//! API 响应与审计日志永不回显任何凭据明文。

use axum::routing::put;

use super::*;

mod protocol;

use protocol::{RemoteObject, S3Config, S3Secret, WebDavConfig, WebDavSecret};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/backup-targets", get(list_targets).post(create_target))
        .route(
            "/backup-targets/{id}",
            put(update_target).delete(delete_target),
        )
        .route("/backup-targets/{id}/test", post(test_target))
        .route("/backup-targets/{id}/objects", get(list_objects))
        .route("/backup-targets/{id}/fetch", post(fetch_object))
        .route("/backups/{id}/remote-upload", post(upload_backup))
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupTargetView {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub enabled: bool,
    pub has_secret: bool,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub base_url: String,
    pub prefix: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_check_at: Option<i64>,
    pub last_check_status: Option<String>,
    pub last_check_detail: Option<String>,
}

#[derive(Serialize)]
struct TargetList {
    items: Vec<BackupTargetView>,
}

#[derive(Serialize)]
struct ObjectList {
    items: Vec<RemoteObject>,
}

#[derive(Serialize)]
struct TestResult {
    ok: bool,
    status: String,
    detail: String,
    checked_at: i64,
}

#[derive(Serialize)]
struct RemoteCopyView {
    id: i64,
    backup_id: i64,
    target_id: i64,
    remote_key: String,
    size_bytes: u64,
    sha256: String,
    uploaded_at: i64,
}

#[derive(Deserialize)]
struct TargetBody {
    kind: String,
    name: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    access_key: String,
    #[serde(default)]
    secret_key: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct UploadBody {
    target_id: i64,
}

#[derive(Deserialize)]
struct FetchBody {
    key: String,
}

struct StoredTarget {
    id: i64,
    user_id: i64,
    kind: String,
    name: String,
    config_json: String,
    secret_enc: String,
    enabled: bool,
    created_at: i64,
    updated_at: i64,
    last_check_at: Option<i64>,
    last_check_status: Option<String>,
    last_check_detail: Option<String>,
}

enum DecodedTarget {
    S3(S3Config, S3Secret),
    WebDav(WebDavConfig, WebDavSecret),
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

fn ensure_enabled_module(state: &AppState) -> Result<(), AppError> {
    if !state.modules.is_enabled("backups") {
        return Err(AppError::forbidden(
            "module_disabled",
            rust_i18n::t!("modules.module_disabled").to_string(),
        ));
    }
    Ok(())
}

fn owner_id(access: &FileAccess) -> Result<i64, AppError> {
    if access.user_id <= 0 {
        return Err(AppError::forbidden(
            "backup_target_owner",
            "远程备份目标需要登录个人账号".into(),
        ));
    }
    Ok(access.user_id)
}

fn target_not_found() -> AppError {
    AppError::api(
        StatusCode::NOT_FOUND,
        "backup_target_not_found",
        "远程备份目标不存在",
    )
}

fn parse_target_id(raw: String) -> Result<i64, AppError> {
    let id = raw.parse::<i64>().map_err(|_| target_not_found())?;
    if id <= 0 {
        return Err(target_not_found());
    }
    Ok(id)
}

fn validate_target_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(invalid(
            "backup_target_invalid_name",
            "目标名称须为 1-64 个不含控制字符的字符",
        ));
    }
    Ok(name.to_string())
}

fn map_unique_err(err: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return AppError::api(
            StatusCode::CONFLICT,
            "backup_target_exists",
            "已存在同名的远程备份目标",
        );
    }
    AppError::from(err)
}

fn row_to_target(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredTarget> {
    Ok(StoredTarget {
        id: row.get("id")?,
        user_id: row.get("user_id")?,
        kind: row.get("kind")?,
        name: row.get("name")?,
        config_json: row.get("config_json")?,
        secret_enc: row.get("secret_enc")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        last_check_at: row.get("last_check_at")?,
        last_check_status: row.get("last_check_status")?,
        last_check_detail: row.get("last_check_detail")?,
    })
}

fn load_target_row(
    conn: &Connection,
    user_id: i64,
    id: i64,
) -> Result<Option<StoredTarget>, AppError> {
    Ok(conn
        .query_row(
            "SELECT * FROM backup_targets WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
            row_to_target,
        )
        .optional()?)
}

fn list_target_rows(conn: &Connection, user_id: i64) -> Result<Vec<StoredTarget>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT * FROM backup_targets WHERE user_id = ?1 ORDER BY updated_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([user_id], row_to_target)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn target_to_view(row: StoredTarget) -> BackupTargetView {
    let (endpoint, region, bucket, base_url, prefix) = match row.kind.as_str() {
        "s3" => match serde_json::from_str::<S3Config>(&row.config_json) {
            Ok(cfg) => (
                cfg.endpoint,
                cfg.region,
                cfg.bucket,
                String::new(),
                cfg.prefix,
            ),
            Err(_) => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        },
        "webdav" => match serde_json::from_str::<WebDavConfig>(&row.config_json) {
            Ok(cfg) => (
                String::new(),
                String::new(),
                String::new(),
                cfg.base_url,
                cfg.prefix,
            ),
            Err(_) => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        },
        _ => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    let has_secret = !row.secret_enc.is_empty();
    let _ = row.user_id;
    BackupTargetView {
        id: row.id,
        kind: row.kind,
        name: row.name,
        enabled: row.enabled,
        has_secret,
        endpoint,
        region,
        bucket,
        base_url,
        prefix,
        created_at: row.created_at,
        updated_at: row.updated_at,
        last_check_at: row.last_check_at,
        last_check_status: row.last_check_status,
        last_check_detail: row.last_check_detail,
    }
}

fn decode_target(state: &AppState, row: &StoredTarget) -> Result<DecodedTarget, AppError> {
    let secrets = state.db.secret_store()?;
    let raw_secret = secrets.decrypt(&row.secret_enc)?;
    match row.kind.as_str() {
        "s3" => {
            let cfg: S3Config = serde_json::from_str(&row.config_json)
                .map_err(|_| AppError::Internal("S3 目标配置损坏".into()))?;
            let sec: S3Secret = serde_json::from_str(&raw_secret)
                .map_err(|_| AppError::Internal("S3 目标凭据损坏".into()))?;
            Ok(DecodedTarget::S3(cfg, sec))
        }
        "webdav" => {
            let cfg: WebDavConfig = serde_json::from_str(&row.config_json)
                .map_err(|_| AppError::Internal("WebDAV 目标配置损坏".into()))?;
            let sec: WebDavSecret = serde_json::from_str(&raw_secret)
                .map_err(|_| AppError::Internal("WebDAV 目标凭据损坏".into()))?;
            Ok(DecodedTarget::WebDav(cfg, sec))
        }
        _ => Err(invalid(
            "backup_target_invalid_kind",
            "不支持的远程目标类型",
        )),
    }
}

fn validate_secret_field(raw: &str, label: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err(invalid(
            "backup_target_invalid_secret",
            format!("{label} 不能为空且不能包含控制字符"),
        ));
    }
    Ok(trimmed.to_string())
}

fn prepare_config_and_secret(
    state: &AppState,
    body: &TargetBody,
    existing: Option<&StoredTarget>,
) -> Result<(String, String, String), AppError> {
    let kind = body.kind.trim().to_ascii_lowercase();
    let same_kind = existing.is_some_and(|e| e.kind == kind);
    let prefix = protocol::validate_prefix(&body.prefix)?;
    let store = state.db.secret_store()?;

    match kind.as_str() {
        "s3" => {
            let (endpoint, _, _) = protocol::validate_http_url(&body.endpoint, "S3 Endpoint")?;
            let region = protocol::validate_region(&body.region)?;
            let bucket = protocol::validate_bucket(&body.bucket)?;
            let cfg = S3Config {
                endpoint,
                region,
                bucket,
                prefix,
            };
            let cfg_json = serde_json::to_string(&cfg)
                .map_err(|_| AppError::Internal("序列化 S3 配置失败".into()))?;

            let ak_in = body.access_key.trim();
            let sk_in = body.secret_key.trim();
            let secret_enc = if same_kind && ak_in.is_empty() && sk_in.is_empty() {
                existing.map(|e| e.secret_enc.clone()).unwrap_or_default()
            } else {
                let prev = if same_kind {
                    existing
                        .and_then(|e| store.decrypt(&e.secret_enc).ok())
                        .and_then(|s| serde_json::from_str::<S3Secret>(&s).ok())
                } else {
                    None
                };
                let access_key = if !ak_in.is_empty() {
                    validate_secret_field(ak_in, "Access Key")?
                } else {
                    prev.as_ref().map(|p| p.access_key.clone()).ok_or_else(|| {
                        invalid("backup_target_invalid_secret", "请填写 Access Key")
                    })?
                };
                let secret_key = if !sk_in.is_empty() {
                    validate_secret_field(sk_in, "Secret Key")?
                } else {
                    prev.as_ref().map(|p| p.secret_key.clone()).ok_or_else(|| {
                        invalid("backup_target_invalid_secret", "请填写 Secret Key")
                    })?
                };
                let raw = serde_json::to_string(&S3Secret {
                    access_key,
                    secret_key,
                })
                .map_err(|_| AppError::Internal("序列化 S3 凭据失败".into()))?;
                store.encrypt(&raw)?
            };
            Ok((kind, cfg_json, secret_enc))
        }
        "webdav" => {
            let (base_url, _, _) = protocol::validate_http_url(&body.base_url, "WebDAV 地址")?;
            let cfg = WebDavConfig { base_url, prefix };
            let cfg_json = serde_json::to_string(&cfg)
                .map_err(|_| AppError::Internal("序列化 WebDAV 配置失败".into()))?;

            let user_in = body.username.trim();
            let pass_in = body.password.trim();
            let secret_enc = if same_kind && user_in.is_empty() && pass_in.is_empty() {
                existing.map(|e| e.secret_enc.clone()).unwrap_or_default()
            } else {
                let prev = if same_kind {
                    existing
                        .and_then(|e| store.decrypt(&e.secret_enc).ok())
                        .and_then(|s| serde_json::from_str::<WebDavSecret>(&s).ok())
                } else {
                    None
                };
                let username = if !user_in.is_empty() {
                    validate_secret_field(user_in, "用户名")?
                } else {
                    prev.as_ref()
                        .map(|p| p.username.clone())
                        .ok_or_else(|| invalid("backup_target_invalid_secret", "请填写用户名"))?
                };
                let password = if !pass_in.is_empty() {
                    validate_secret_field(pass_in, "密码")?
                } else {
                    prev.as_ref()
                        .map(|p| p.password.clone())
                        .ok_or_else(|| invalid("backup_target_invalid_secret", "请填写密码"))?
                };
                let raw = serde_json::to_string(&WebDavSecret { username, password })
                    .map_err(|_| AppError::Internal("序列化 WebDAV 凭据失败".into()))?;
                store.encrypt(&raw)?
            };
            Ok((kind, cfg_json, secret_enc))
        }
        _ => Err(invalid(
            "backup_target_invalid_kind",
            "远程目标类型仅支持 s3 或 webdav",
        )),
    }
}

fn target_prefix(target: &DecodedTarget) -> &str {
    match target {
        DecodedTarget::S3(cfg, _) => &cfg.prefix,
        DecodedTarget::WebDav(cfg, _) => &cfg.prefix,
    }
}

fn archive_name_from_remote(key: &str, ts: i64) -> String {
    let stem = protocol::safe_basename(key)
        .ok()
        .map(|base| {
            let s = base.trim_end_matches(".tar.gz").trim_end_matches(".gz");
            s.chars().take(80).collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ts.to_string());
    let candidate = format!("remote-{stem}");
    if backup::valid_name(&candidate) {
        candidate
    } else {
        format!("remote-{ts}")
    }
}

fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    let _ = fs::remove_file(from);
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

async fn list_targets(access: FileAccess) -> Result<Json<ApiResponse<TargetList>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let state = access.state.clone();
    let items = tokio::task::spawn_blocking(move || -> Result<Vec<BackupTargetView>, AppError> {
        let conn = open_conn(&state)?;
        Ok(list_target_rows(&conn, user_id)?
            .into_iter()
            .map(target_to_view)
            .collect())
    })
    .await
    .map_err(|e| AppError::Internal(format!("list backup targets: {e}")))??;
    Ok(Json(ApiResponse {
        data: TargetList { items },
    }))
}

async fn create_target(
    access: FileAccess,
    payload: Result<Json<TargetBody>, JsonRejection>,
) -> Result<Json<ApiResponse<BackupTargetView>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let Json(body) = payload.map_err(bad_request)?;
    let name = validate_target_name(&body.name)?;
    let started = Instant::now();
    let state = access.state.clone();
    let audit_kind = body.kind.trim().to_ascii_lowercase();
    let audit_name = name.clone();
    let enabled = body.enabled;
    let result = tokio::task::spawn_blocking(move || -> Result<BackupTargetView, AppError> {
        let (kind, cfg_json, secret_enc) = prepare_config_and_secret(&state, &body, None)?;
        let conn = open_conn(&state)?;
        let now = now_unix();
        conn.execute(
            "INSERT INTO backup_targets
             (user_id, kind, name, config_json, secret_enc, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                user_id,
                kind,
                name,
                cfg_json,
                secret_enc,
                i64::from(enabled),
                now,
                now
            ],
        )
        .map_err(map_unique_err)?;
        let id = conn.last_insert_rowid();
        let row = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
        Ok(target_to_view(row))
    })
    .await
    .map_err(|e| AppError::Internal(format!("create backup target: {e}")))?;
    let detail = json!({"kind": audit_kind, "name": audit_name, "enabled": enabled});
    let data = access
        .audited("backup.target.create", &audit_name, detail, started, result)
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn update_target(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<TargetBody>, JsonRejection>,
) -> Result<Json<ApiResponse<BackupTargetView>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let id = parse_target_id(id)?;
    let Json(body) = payload.map_err(bad_request)?;
    let name = validate_target_name(&body.name)?;
    let started = Instant::now();
    let state = access.state.clone();
    let audit_kind = body.kind.trim().to_ascii_lowercase();
    let audit_name = name.clone();
    let enabled = body.enabled;
    let result = tokio::task::spawn_blocking(move || -> Result<BackupTargetView, AppError> {
        let conn = open_conn(&state)?;
        let existing = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
        let (kind, cfg_json, secret_enc) =
            prepare_config_and_secret(&state, &body, Some(&existing))?;
        let now = now_unix();
        conn.execute(
            "UPDATE backup_targets
             SET kind = ?1, name = ?2, config_json = ?3, secret_enc = ?4, enabled = ?5, updated_at = ?6
             WHERE id = ?7 AND user_id = ?8",
            params![
                kind,
                name,
                cfg_json,
                secret_enc,
                i64::from(enabled),
                now,
                id,
                user_id
            ],
        )
        .map_err(map_unique_err)?;
        let row = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
        Ok(target_to_view(row))
    })
    .await
    .map_err(|e| AppError::Internal(format!("update backup target: {e}")))?;
    let detail = json!({"id": id, "kind": audit_kind, "name": audit_name, "enabled": enabled});
    let data = access
        .audited(
            "backup.target.update",
            &id.to_string(),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn delete_target(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let id = parse_target_id(id)?;
    let started = Instant::now();
    let state = access.state.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        let conn = open_conn(&state)?;
        let existing = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
        conn.execute(
            "DELETE FROM backup_targets WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(existing.name)
    })
    .await
    .map_err(|e| AppError::Internal(format!("delete backup target: {e}")))?;
    let detail = json!({"id": id});
    let name = access
        .audited(
            "backup.target.delete",
            &id.to_string(),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse {
        data: json!({"id": id, "name": name, "deleted": true}),
    }))
}

async fn test_target(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<TestResult>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let id = parse_target_id(id)?;
    let started = Instant::now();
    let state = access.state.clone();
    let (target_name, res) =
        tokio::task::spawn_blocking(move || -> Result<(String, TestResult), AppError> {
            let conn = open_conn(&state)?;
            let row = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
            let name = row.name.clone();
            let outcome = match decode_target(&state, &row) {
                Ok(DecodedTarget::S3(cfg, sec)) => protocol::s3_test(&cfg, &sec),
                Ok(DecodedTarget::WebDav(cfg, sec)) => protocol::webdav_test(&cfg, &sec),
                Err(e) => Err(e),
            };
            let checked_at = now_unix();
            let (ok, status, detail) = match outcome {
                Ok(msg) => (true, "ok".to_string(), msg),
                Err(err) => (false, "error".to_string(), err.to_string()),
            };
            let detail_trimmed: String = detail.chars().take(240).collect();
            conn.execute(
                "UPDATE backup_targets
             SET last_check_at = ?1, last_check_status = ?2, last_check_detail = ?3
             WHERE id = ?4 AND user_id = ?5",
                params![checked_at, status, detail_trimmed, id, user_id],
            )?;
            Ok((
                name,
                TestResult {
                    ok,
                    status,
                    detail: detail_trimmed,
                    checked_at,
                },
            ))
        })
        .await
        .map_err(|e| AppError::Internal(format!("test backup target: {e}")))??;

    let audit_result = if res.ok { "success" } else { "failure" };
    let detail = json!({"id": id, "name": target_name, "status": res.status});
    if let Err(e) = crate::audit::write_audit(
        &access.state.db,
        &access.actor,
        &access.ip,
        "backup.target.test",
        &id.to_string(),
        audit_result,
        &detail,
        started.elapsed().as_millis() as i64,
    )
    .await
    {
        tracing::error!(error = %e, "failed to audit backup target test");
    }
    Ok(Json(ApiResponse { data: res }))
}

async fn list_objects(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ApiResponse<ObjectList>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let id = parse_target_id(id)?;
    let state = access.state.clone();
    let items = tokio::task::spawn_blocking(move || -> Result<Vec<RemoteObject>, AppError> {
        let conn = open_conn(&state)?;
        let row = load_target_row(&conn, user_id, id)?.ok_or_else(target_not_found)?;
        match decode_target(&state, &row)? {
            DecodedTarget::S3(cfg, sec) => protocol::s3_list(&cfg, &sec, None),
            DecodedTarget::WebDav(cfg, sec) => protocol::webdav_list(&cfg, &sec),
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("list remote backup objects: {e}")))??;
    Ok(Json(ApiResponse {
        data: ObjectList { items },
    }))
}

async fn upload_backup(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<UploadBody>, JsonRejection>,
) -> Result<Json<ApiResponse<RemoteCopyView>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let backup_id = parse_id(id)?;
    let Json(body) = payload.map_err(bad_request)?;
    if body.target_id <= 0 {
        return Err(target_not_found());
    }
    let target_id = body.target_id;
    let started = Instant::now();
    let state = access.state.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<RemoteCopyView, AppError> {
        let conn = open_conn(&state)?;
        let job = get_job(&conn, backup_id)?.ok_or_else(not_found)?;
        if job.status != "completed" {
            return Err(invalid("backup_not_ready", "该备份尚未完成，无法上传"));
        }
        let target_row =
            load_target_row(&conn, user_id, target_id)?.ok_or_else(target_not_found)?;
        if !target_row.enabled {
            return Err(invalid("backup_target_disabled", "该远程目标已停用"));
        }
        let decoded = decode_target(&state, &target_row)?;
        let path = safe_archive_path(&state.config.storage.db_path, &job.filename)?;
        let (size_bytes, sha256) = hash_file(&path)?;
        let remote_key = protocol::remote_key_for(target_prefix(&decoded), &job.filename);
        match decoded {
            DecodedTarget::S3(cfg, sec) => {
                let file = backup_file(&path)?;
                protocol::s3_put(&cfg, &sec, &remote_key, file, size_bytes, &sha256)?;
            }
            DecodedTarget::WebDav(cfg, sec) => {
                protocol::webdav_put(&cfg, &sec, &remote_key, &path, size_bytes)?;
            }
        }
        let uploaded_at = now_unix();
        conn.execute(
            "INSERT INTO backup_remote_copies
             (backup_id, target_id, remote_key, size_bytes, sha256, uploaded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                backup_id,
                target_id,
                remote_key,
                size_bytes as i64,
                sha256,
                uploaded_at
            ],
        )?;
        Ok(RemoteCopyView {
            id: conn.last_insert_rowid(),
            backup_id,
            target_id,
            remote_key,
            size_bytes,
            sha256,
            uploaded_at,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("upload backup to remote: {e}")))?;

    let detail = match &result {
        Ok(copy) => json!({
            "backup_id": backup_id,
            "target_id": target_id,
            "remote_key": copy.remote_key,
            "size_bytes": copy.size_bytes,
        }),
        Err(_) => json!({"backup_id": backup_id, "target_id": target_id}),
    };
    let data = access
        .audited(
            "backup.remote.upload",
            &backup_id.to_string(),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

async fn fetch_object(
    access: FileAccess,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<FetchBody>, JsonRejection>,
) -> Result<Json<ApiResponse<BackupJobView>>, AppError> {
    ensure_enabled_module(&access.state)?;
    let user_id = owner_id(&access)?;
    let target_id = parse_target_id(id)?;
    let Json(body) = payload.map_err(bad_request)?;
    let requested_key = body.key.trim().to_string();
    let started = Instant::now();
    let state = access.state.clone();
    let audit_key = requested_key.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<BackupJobView, AppError> {
        let conn = open_conn(&state)?;
        let target_row =
            load_target_row(&conn, user_id, target_id)?.ok_or_else(target_not_found)?;
        if !target_row.enabled {
            return Err(invalid("backup_target_disabled", "该远程目标已停用"));
        }
        let target_name = target_row.name.clone();
        let decoded = decode_target(&state, &target_row)?;
        let remote_key = protocol::validate_object_key(&requested_key, target_prefix(&decoded))?;
        let _ = protocol::safe_basename(&remote_key)?;

        let root = center_root(&state.config.storage.db_path)?;
        let ts = now_unix();
        let temp_path = root.join(format!(".remote-fetch-{}.tmp", random_hex(12)));
        let _guard = TempFileGuard(temp_path.clone());
        let mut temp_file = private_file(&temp_path)?;
        let (size_bytes, sha256) = match decoded {
            DecodedTarget::S3(cfg, sec) => {
                protocol::s3_get(&cfg, &sec, &remote_key, &mut temp_file, MAX_ARCHIVE_BYTES)?
            }
            DecodedTarget::WebDav(cfg, sec) => {
                protocol::webdav_get(&cfg, &sec, &remote_key, &mut temp_file, MAX_ARCHIVE_BYTES)?
            }
        };
        drop(temp_file);

        let expected_sha: Option<String> = conn
            .query_row(
                "SELECT sha256 FROM backup_remote_copies
                 WHERE target_id = ?1 AND remote_key = ?2
                 ORDER BY id DESC LIMIT 1",
                params![target_id, remote_key],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(expected) = expected_sha
            && expected != sha256
        {
            return Err(invalid(
                "remote_digest_mismatch",
                "远程对象 SHA-256 校验与上传记录不一致",
            ));
        }

        let (kind, job_target_id) = match archive_manifest(&temp_path) {
            Ok((manifest, _)) => (manifest.kind, manifest.target_id),
            Err(_) => ("system".to_string(), String::new()),
        };

        let mut final_filename = String::new();
        let mut moved = false;
        for _ in 0..16 {
            let candidate = format!("remote-{ts}-{}.tar.gz", random_hex(6));
            let dest = root.join(&candidate);
            match move_no_replace(&temp_path, &dest) {
                Ok(()) => {
                    final_filename = candidate;
                    moved = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        if !moved {
            return Err(AppError::Internal("无法分配唯一的本地归档文件名".into()));
        }

        let job = BackupJob {
            id: 0,
            kind,
            target_id: job_target_id,
            name: archive_name_from_remote(&remote_key, ts),
            filename: final_filename,
            size_bytes,
            status: "completed".into(),
            created_at: ts,
            finished_at: Some(now_unix()),
            note: format!("远程拉取：{target_name}"),
        };
        let mut saved = job;
        saved.id = insert_job(&conn, &saved)?;
        let mut view = view_for(&state, saved)?;
        view.download_url = format!("/api/v1/backups/{}/download", view.job.id);
        Ok(view)
    })
    .await
    .map_err(|e| AppError::Internal(format!("fetch remote backup: {e}")))?;

    let detail = match &result {
        Ok(view) => json!({
            "target_id": target_id,
            "remote_key": audit_key,
            "backup_id": view.job.id,
            "filename": view.job.filename,
            "size_bytes": view.job.size_bytes,
        }),
        Err(_) => json!({"target_id": target_id, "remote_key": audit_key}),
    };
    let data = access
        .audited(
            "backup.remote.fetch",
            &target_id.to_string(),
            detail,
            started,
            result,
        )
        .await?;
    Ok(Json(ApiResponse { data }))
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{now_unix, random_hex, sha256_hex},
        config::Config,
        db::Db,
        metrics::MetricsHub,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener as StdTcpListener},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };
    use tokio::net::{TcpListener, TcpStream};

    const SESSION: &str = "Cookie: zaook_session=session\r\nX-CSRF-Token: csrf\r\n";
    const SESSION_B: &str = "Cookie: zaook_session=session-b\r\nX-CSRF-Token: csrf-b\r\n";

    struct App {
        root: PathBuf,
        state: AppState,
        addr: SocketAddr,
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl App {
        async fn new() -> Self {
            let root = std::env::temp_dir().join(format!("zaook-btarget-{}", random_hex(12)));
            let resolved =
                Config::load_or_init(Some(&root.join("panel.toml")), Some(&root.join("data")))
                    .unwrap();
            let db = Db::open(&resolved.config.storage.db_path).unwrap();
            let now = now_unix();
            let uid = db
                .create_user("admin".into(), "!".into(), now)
                .await
                .unwrap();
            db.create_session(
                uid,
                sha256_hex("session"),
                "csrf".into(),
                "127.0.0.1".into(),
                "test".into(),
                now,
                now + 3600,
            )
            .await
            .unwrap();
            let state = AppState::new(resolved.config, resolved.config_path, db, MetricsHub::new())
                .await
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::api_router(state.clone());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self { root, state, addr }
        }

        async fn add_user_b(&self) {
            let now = now_unix();
            let conn = open_conn(&self.state).unwrap();
            conn.execute(
                "INSERT INTO users (username, password_hash, role, created_at, updated_at)
                 VALUES ('userb', '!', 'operator', ?1, ?1)",
                [now],
            )
            .unwrap();
            let uid = conn.last_insert_rowid();
            drop(conn);
            self.state
                .db
                .create_session(
                    uid,
                    sha256_hex("session-b"),
                    "csrf-b".into(),
                    "127.0.0.1".into(),
                    "test".into(),
                    now,
                    now + 3600,
                )
                .await
                .unwrap();
        }

        async fn json_as(
            &self,
            session_hdr: &str,
            method: &str,
            path: &str,
            expected_status: u16,
            body: &str,
        ) -> Value {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = TcpStream::connect(self.addr).await.unwrap();
            let content_type = if body.is_empty() {
                String::new()
            } else {
                "Content-Type: application/json\r\n".to_string()
            };
            let req = format!(
                "{method} /api/v1{path} HTTP/1.0\r\nHost: localhost\r\n{session_hdr}{content_type}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.unwrap();
            let end = response.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
            let payload = response.split_off(end + 4);
            let head = String::from_utf8(response).unwrap();
            let code = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            assert_eq!(
                code,
                expected_status,
                "{method} {path}: {head}\n{}",
                String::from_utf8_lossy(&payload)
            );
            serde_json::from_slice(&payload).unwrap()
        }

        async fn json(&self, method: &str, path: &str, status: u16, body: &str) -> Value {
            self.json_as(SESSION, method, path, status, body).await
        }
    }

    struct MockRequest {
        method: String,
        target: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    struct MockServer {
        url: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Option<MockRequest> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut request_line = String::new();
        let n = reader.read_line(&mut request_line).ok()?;
        if n == 0 {
            return None;
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).ok()?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let chunked = headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        let mut body = Vec::new();
        if chunked {
            // ureq streams request bodies from readers as chunked frames; the mock
            // must consume them before replying or the client sees a broken pipe.
            loop {
                let mut size_line = String::new();
                if reader.read_line(&mut size_line).ok()? == 0 {
                    return None;
                }
                let size_hex = size_line.trim().split(';').next().unwrap_or("");
                let size = usize::from_str_radix(size_hex, 16).ok()?;
                if size == 0 {
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).ok()? == 0 {
                            return None;
                        }
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                    }
                    break;
                }
                let mut chunk = vec![0u8; size];
                reader.read_exact(&mut chunk).ok()?;
                body.extend_from_slice(&chunk);
                let mut crlf = [0u8; 2];
                reader.read_exact(&mut crlf).ok()?;
                if &crlf != b"\r\n" {
                    return None;
                }
            }
        } else {
            let content_length = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            body.resize(content_length, 0);
            if content_length > 0 {
                reader.read_exact(&mut body).ok()?;
            }
        }
        Some(MockRequest {
            method,
            target,
            headers,
            body,
        })
    }

    fn start_mock_server<F>(handler: F) -> MockServer
    where
        F: Fn(MockRequest) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handler = Arc::new(handler);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let handler = handler.clone();
                        // Handle each connection independently: a slow client must not
                        // block accept() and starve the remaining requests in the test.
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            if let Some(req) = read_http_request(&mut stream) {
                                let (code, ctype, body) = handler(req);
                                let head = format!(
                                    "HTTP/1.1 {code} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(&body);
                                let _ = stream.flush();
                            }
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        MockServer {
            url: format!("http://{addr}"),
            stop,
            handle: Some(handle),
        }
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    #[test]
    fn s3_sigv4_matches_official_aws_vector() {
        let auth = protocol::sign_v4(
            "GET",
            "/test.txt",
            &[],
            &[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                (
                    "x-amz-content-sha256",
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                ),
                ("x-amz-date", "20130524T000000Z"),
            ],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "20130524T000000Z",
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let (amz, stamp) = protocol::format_amz_datetime(1_369_353_600);
        assert_eq!(amz, "20130524T000000Z");
        assert_eq!(stamp, "20130524");
    }

    #[test]
    fn validation_rejects_traversal_bad_schemes_buckets_and_control_chars() {
        for bad_url in [
            "",
            "file:///etc/passwd",
            "ftp://example.com",
            "javascript:alert(1)",
            "https://user:pass@example.com",
            "https://example.com/../escape",
            "https://example.com/a\nb",
            "https://example.com?q=1",
        ] {
            assert!(
                protocol::validate_http_url(bad_url, "URL").is_err(),
                "expected reject for URL {bad_url:?}"
            );
        }
        assert_eq!(
            protocol::validate_http_url("HTTPS://s3.example.com:9000/base/", "URL").unwrap(),
            (
                "https://s3.example.com:9000/base".to_string(),
                "s3.example.com:9000".to_string(),
                "/base".to_string()
            )
        );
        for bad_bucket in [
            "ab",
            "UpperCase",
            "a..b",
            "a/b",
            "-lead",
            "trail-",
            &"a".repeat(64),
        ] {
            assert!(
                protocol::validate_bucket(bad_bucket).is_err(),
                "expected reject for bucket {bad_bucket:?}"
            );
        }
        assert_eq!(
            protocol::validate_bucket("my-backup.bucket-1").unwrap(),
            "my-backup.bucket-1"
        );

        for bad_prefix in ["/abs", "a/../b", "a\\b", "a\tb", "a//b", "a?b"] {
            assert!(
                protocol::validate_prefix(bad_prefix).is_err(),
                "expected reject for prefix {bad_prefix:?}"
            );
        }
        assert_eq!(
            protocol::validate_prefix("prod/backups/").unwrap(),
            "prod/backups"
        );

        for bad_key in [
            "",
            "/abs",
            "a/../b",
            "a\\b",
            "a\nb",
            "dir/",
            "other/file.tar.gz",
        ] {
            assert!(
                protocol::validate_object_key(bad_key, "prod").is_err(),
                "expected reject for key {bad_key:?}"
            );
        }
        assert_eq!(
            protocol::validate_object_key("prod/zaook/a.tar.gz", "prod").unwrap(),
            "prod/zaook/a.tar.gz"
        );
    }

    #[test]
    fn xml_parsers_handle_s3_entities_and_webdav_namespaces() {
        let s3_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
              <Contents>
                <Key>prod/zaook/a&amp;b&lt;1&gt;&quot;x&apos;.tar.gz</Key>
                <LastModified>2026-01-01T00:00:00.000Z</LastModified>
                <Size>2048</Size>
              </Contents>
              <Contents>
                <Key>prod/zaook/</Key>
                <Size>0</Size>
              </Contents>
            </ListBucketResult>"#;
        let parsed = protocol::parse_s3_list_xml(s3_xml).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].key, "prod/zaook/a&b<1>\"x'.tar.gz");
        assert_eq!(parsed[0].size, 2048);

        let dav_xml = r#"<?xml version="1.0"?>
            <d:multistatus xmlns:d="DAV:">
              <d:response>
                <d:href>/dav/prod/zaook/</d:href>
                <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
              </d:response>
              <D:response>
                <D:href>/dav/prod/zaook/system-1.tar.gz</D:href>
                <D:propstat><D:prop>
                  <D:resourcetype/>
                  <D:getcontentlength>4096</D:getcontentlength>
                  <D:getlastmodified>Thu, 01 Jan 2026 00:00:00 GMT</D:getlastmodified>
                </D:prop></D:propstat>
              </D:response>
              <d:response>
                <d:href>/dav/other/ignored.tar.gz</d:href>
                <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>10</d:getcontentlength></d:prop></d:propstat>
              </d:response>
            </d:multistatus>"#;
        let (items, has_zaook_dir) = protocol::parse_webdav_multistatus(dav_xml, "/dav", "prod");
        assert!(has_zaook_dir);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, "prod/zaook/system-1.tar.gz");
        assert_eq!(items[0].size, 4096);
    }

    #[tokio::test]
    async fn secrets_are_encrypted_in_db_and_omitted_from_api_dto() {
        let app = App::new().await;
        let created = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "s3",
                    "name": "vault-s3",
                    "endpoint": "https://s3.example.com",
                    "region": "us-east-1",
                    "bucket": "my-backups",
                    "prefix": "prod",
                    "access_key": "AK_SUPER_SECRET",
                    "secret_key": "SK_SUPER_SECRET",
                })
                .to_string(),
            )
            .await;
        let id = created["data"]["id"].as_i64().unwrap();
        assert_eq!(created["data"]["has_secret"], true);
        let serialized = created.to_string();
        assert!(!serialized.contains("AK_SUPER_SECRET"));
        assert!(!serialized.contains("SK_SUPER_SECRET"));

        let conn = open_conn(&app.state).unwrap();
        let (cfg_json, secret_enc): (String, String) = conn
            .query_row(
                "SELECT config_json, secret_enc FROM backup_targets WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        drop(conn);
        assert!(secret_enc.starts_with("v1:"));
        assert!(!secret_enc.contains("AK_SUPER_SECRET"));
        assert!(!secret_enc.contains("SK_SUPER_SECRET"));
        assert!(!cfg_json.contains("AK_SUPER_SECRET"));
        assert!(!cfg_json.contains("SK_SUPER_SECRET"));

        // PUT with blank secret keeps existing encrypted credentials.
        let updated = app
            .json(
                "PUT",
                &format!("/backup-targets/{id}"),
                200,
                &json!({
                    "kind": "s3",
                    "name": "vault-s3-renamed",
                    "endpoint": "https://s3.example.com",
                    "region": "ap-east-1",
                    "bucket": "my-backups",
                    "prefix": "prod",
                    "access_key": "",
                    "secret_key": "",
                })
                .to_string(),
            )
            .await;
        assert_eq!(updated["data"]["region"], "ap-east-1");
        assert_eq!(updated["data"]["has_secret"], true);
        let conn = open_conn(&app.state).unwrap();
        let after_enc: String = conn
            .query_row(
                "SELECT secret_enc FROM backup_targets WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after_enc, secret_enc);
    }

    #[tokio::test]
    async fn s3_end_to_end_test_upload_list_and_fetch_with_mock_server() {
        let store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let store_srv = store.clone();
        let seen_auth: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_auth_srv = seen_auth.clone();
        let mock = start_mock_server(move |req| {
            let auth = req
                .headers
                .get("authorization")
                .cloned()
                .unwrap_or_default();
            assert!(
                auth.starts_with("AWS4-HMAC-SHA256 "),
                "missing SigV4 header: {auth}"
            );
            assert!(req.headers.contains_key("x-amz-content-sha256"));
            seen_auth_srv.lock().unwrap().push(auth);
            let path = req.target.split('?').next().unwrap_or("");
            if req.method == "PUT" {
                let key = path.trim_start_matches("/test-bucket/").to_string();
                store_srv.lock().unwrap().insert(key, req.body);
                return (200, "text/plain", Vec::new());
            }
            if req.method == "GET" && req.target.contains("list-type=2") {
                let mut xml = String::from(r#"<?xml version="1.0"?><ListBucketResult>"#);
                for (k, v) in store_srv.lock().unwrap().iter() {
                    xml.push_str(&format!(
                        "<Contents><Key>{}</Key><Size>{}</Size><LastModified>2026-01-01T00:00:00Z</LastModified></Contents>",
                        xml_escape(k),
                        v.len()
                    ));
                }
                xml.push_str("</ListBucketResult>");
                return (200, "application/xml", xml.into_bytes());
            }
            if req.method == "GET" {
                let key = path.trim_start_matches("/test-bucket/");
                if let Some(bytes) = store_srv.lock().unwrap().get(key) {
                    return (200, "application/gzip", bytes.clone());
                }
            }
            (404, "text/plain", Vec::new())
        });

        let app = App::new().await;
        let created_backup = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "system", "name": "src-s3"}).to_string(),
            )
            .await;
        let backup_id = created_backup["data"]["id"].as_i64().unwrap();
        let src_filename = created_backup["data"]["filename"]
            .as_str()
            .unwrap()
            .to_string();
        let src_path = safe_archive_path(&app.state.config.storage.db_path, &src_filename).unwrap();
        let orig_bytes = fs::read(&src_path).unwrap();

        let target = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "s3",
                    "name": "mock-s3",
                    "endpoint": mock.url,
                    "region": "us-east-1",
                    "bucket": "test-bucket",
                    "prefix": "hub",
                    "access_key": "AKTEST123",
                    "secret_key": "SKTEST456",
                })
                .to_string(),
            )
            .await;
        let target_id = target["data"]["id"].as_i64().unwrap();

        let test_res = app
            .json(
                "POST",
                &format!("/backup-targets/{target_id}/test"),
                200,
                "{}",
            )
            .await;
        assert_eq!(test_res["data"]["ok"], true);
        assert_eq!(test_res["data"]["status"], "ok");

        let copy = app
            .json(
                "POST",
                &format!("/backups/{backup_id}/remote-upload"),
                200,
                &json!({"target_id": target_id}).to_string(),
            )
            .await;
        let remote_key = copy["data"]["remote_key"].as_str().unwrap().to_string();
        assert_eq!(remote_key, format!("hub/zaook/{src_filename}"));
        assert_eq!(
            copy["data"]["size_bytes"].as_u64().unwrap(),
            orig_bytes.len() as u64
        );

        let objects = app
            .json(
                "GET",
                &format!("/backup-targets/{target_id}/objects"),
                200,
                "",
            )
            .await;
        assert_eq!(objects["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(objects["data"]["items"][0]["key"], remote_key);

        let fetched = app
            .json(
                "POST",
                &format!("/backup-targets/{target_id}/fetch"),
                200,
                &json!({"key": remote_key}).to_string(),
            )
            .await;
        let fetched_filename = fetched["data"]["filename"].as_str().unwrap();
        assert_ne!(fetched_filename, src_filename);
        let fetched_path =
            safe_archive_path(&app.state.config.storage.db_path, fetched_filename).unwrap();
        assert_eq!(fs::read(fetched_path).unwrap(), orig_bytes);
        assert_eq!(fs::read(src_path).unwrap(), orig_bytes);

        let logs = app
            .state
            .db
            .list_audit(1, 50, Some("backup.".into()))
            .await
            .unwrap();
        let actions: Vec<&str> = logs.0.iter().map(|r| r.action.as_str()).collect();
        for expected in [
            "backup.target.create",
            "backup.target.test",
            "backup.remote.upload",
            "backup.remote.fetch",
        ] {
            assert!(
                actions.contains(&expected),
                "missing audit action {expected} in {actions:?}"
            );
        }
        assert!(seen_auth.lock().unwrap().len() >= 4);
    }

    #[tokio::test]
    async fn webdav_end_to_end_upload_list_fetch_and_error_mapping() {
        let expected_auth = format!("Basic {}", STANDARD.encode(b"davuser:davsecret999"));
        let store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let store_srv = store.clone();
        let auth_srv = expected_auth.clone();
        let mock = start_mock_server(move |req| {
            let got_auth = req
                .headers
                .get("authorization")
                .cloned()
                .unwrap_or_default();
            if got_auth != auth_srv {
                if got_auth.contains("forbidden") || req.target.contains("/forbid") {
                    return (403, "text/plain", b"forbidden".to_vec());
                }
                return (401, "text/plain", b"unauthorized".to_vec());
            }
            if req.method == "MKCOL" {
                return (201, "text/plain", Vec::new());
            }
            if req.method == "PROPFIND" {
                if req.target.contains("/forbid") {
                    return (403, "text/plain", Vec::new());
                }
                let mut xml = String::from(
                    r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">
                       <d:response><d:href>/dav/bak/zaook/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>"#,
                );
                for (k, v) in store_srv.lock().unwrap().iter() {
                    xml.push_str(&format!(
                        "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getlastmodified>Thu, 01 Jan 2026 00:00:00 GMT</D:getlastmodified></D:prop></D:propstat></D:response>",
                        xml_escape(k),
                        v.len()
                    ));
                }
                xml.push_str("</d:multistatus>");
                return (207, "application/xml", xml.into_bytes());
            }
            if req.method == "PUT" {
                store_srv.lock().unwrap().insert(req.target, req.body);
                return (201, "text/plain", Vec::new());
            }
            if req.method == "GET"
                && let Some(bytes) = store_srv.lock().unwrap().get(&req.target)
            {
                return (200, "application/gzip", bytes.clone());
            }
            (404, "text/plain", Vec::new())
        });

        let app = App::new().await;
        let created_backup = app
            .json(
                "POST",
                "/backups",
                200,
                &json!({"kind": "system", "name": "src-dav"}).to_string(),
            )
            .await;
        let backup_id = created_backup["data"]["id"].as_i64().unwrap();
        let src_filename = created_backup["data"]["filename"]
            .as_str()
            .unwrap()
            .to_string();

        let target = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "webdav",
                    "name": "mock-dav",
                    "base_url": format!("{}/dav", mock.url),
                    "prefix": "bak",
                    "username": "davuser",
                    "password": "davsecret999",
                })
                .to_string(),
            )
            .await;
        let target_id = target["data"]["id"].as_i64().unwrap();

        let test_res = app
            .json(
                "POST",
                &format!("/backup-targets/{target_id}/test"),
                200,
                "{}",
            )
            .await;
        assert_eq!(test_res["data"]["ok"], true);

        let copy = app
            .json(
                "POST",
                &format!("/backups/{backup_id}/remote-upload"),
                200,
                &json!({"target_id": target_id}).to_string(),
            )
            .await;
        let remote_key = copy["data"]["remote_key"].as_str().unwrap().to_string();
        assert_eq!(remote_key, format!("bak/zaook/{src_filename}"));

        let objects = app
            .json(
                "GET",
                &format!("/backup-targets/{target_id}/objects"),
                200,
                "",
            )
            .await;
        assert_eq!(objects["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(objects["data"]["items"][0]["key"], remote_key);

        let fetched = app
            .json(
                "POST",
                &format!("/backup-targets/{target_id}/fetch"),
                200,
                &json!({"key": remote_key}).to_string(),
            )
            .await;
        assert_eq!(fetched["data"]["status"], "completed");

        // Verify 401 maps to remote_auth_failed without leaking password.
        let bad = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "webdav",
                    "name": "bad-dav",
                    "base_url": format!("{}/dav", mock.url),
                    "prefix": "bak",
                    "username": "davuser",
                    "password": "wrong-password-leak-check",
                })
                .to_string(),
            )
            .await;
        let bad_id = bad["data"]["id"].as_i64().unwrap();
        let err_401 = app
            .json("GET", &format!("/backup-targets/{bad_id}/objects"), 502, "")
            .await;
        assert_eq!(
            err_401["error"]["code"], "remote_auth_failed",
            "401 response: {err_401}"
        );
        assert!(!err_401.to_string().contains("wrong-password-leak-check"));

        // Verify 403 maps to remote_forbidden.
        let forbid = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "webdav",
                    "name": "forbid-dav",
                    "base_url": format!("{}/forbid", mock.url),
                    "prefix": "bak",
                    "username": "davuser",
                    "password": "davsecret999",
                })
                .to_string(),
            )
            .await;
        let forbid_id = forbid["data"]["id"].as_i64().unwrap();
        let err_403 = app
            .json(
                "GET",
                &format!("/backup-targets/{forbid_id}/objects"),
                502,
                "",
            )
            .await;
        assert_eq!(
            err_403["error"]["code"], "remote_forbidden",
            "403 response: {err_403}"
        );
    }

    #[tokio::test]
    async fn targets_are_isolated_per_user() {
        let app = App::new().await;
        app.add_user_b().await;
        let created = app
            .json(
                "POST",
                "/backup-targets",
                200,
                &json!({
                    "kind": "s3",
                    "name": "user-a-target",
                    "endpoint": "https://s3.example.com",
                    "region": "us-east-1",
                    "bucket": "user-a-bucket",
                    "access_key": "ak-a",
                    "secret_key": "sk-a",
                })
                .to_string(),
            )
            .await;
        let id = created["data"]["id"].as_i64().unwrap();

        let list_b = app
            .json_as(SESSION_B, "GET", "/backup-targets", 200, "")
            .await;
        assert_eq!(list_b["data"]["items"].as_array().unwrap().len(), 0);

        app.json_as(
            SESSION_B,
            "PUT",
            &format!("/backup-targets/{id}"),
            404,
            &json!({
                "kind": "s3",
                "name": "hijack",
                "endpoint": "https://s3.example.com",
                "region": "us-east-1",
                "bucket": "user-a-bucket",
            })
            .to_string(),
        )
        .await;
        app.json_as(
            SESSION_B,
            "DELETE",
            &format!("/backup-targets/{id}"),
            404,
            "",
        )
        .await;
        app.json_as(
            SESSION_B,
            "POST",
            &format!("/backup-targets/{id}/test"),
            404,
            "{}",
        )
        .await;
        app.json_as(
            SESSION_B,
            "GET",
            &format!("/backup-targets/{id}/objects"),
            404,
            "",
        )
        .await;
        app.json_as(
            SESSION_B,
            "POST",
            &format!("/backup-targets/{id}/fetch"),
            404,
            &json!({"key": "zaook/file.tar.gz"}).to_string(),
        )
        .await;
    }

    #[test]
    fn existing_epoch_db_gains_target_tables_via_feature_schema() {
        let dir = std::env::temp_dir().join(format!("zaook-epoch-{}", random_hex(10)));
        ensure_dir(&dir, 0o700).unwrap();
        let db_path = dir.join("zaook.db");
        {
            let _db = Db::open(&db_path).unwrap();
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("DROP TABLE backup_remote_copies; DROP TABLE backup_targets;")
                .unwrap();
        }
        let _reopened = Db::open(&db_path).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        for table in ["backup_targets", "backup_remote_copies"] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                exists, 1,
                "table {table} should be recreated by FEATURE_SCHEMA"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
