//! 聚合邮箱模块：多账号 IMAP/SMTP 收发的领域服务、虚拟后端与后台任务装配。

use std::{path::PathBuf, sync::Arc};

use axum::Router;

use crate::{api::AppState, db::Db, error::AppError, secret::SecretStore};

pub mod backend;
pub mod fixtures;
pub mod imap_client;
pub mod mime;
pub mod model;
pub mod outbox;
pub mod providers;
pub mod smtp_client;
pub mod store;
pub mod sync;

/// 发送撤销窗口（秒）。
pub const UNDO_WINDOW_SEC: i64 = 10;
/// 默认同步间隔（秒）。
pub const DEFAULT_SYNC_INTERVAL_SEC: i64 = 60;
/// 默认缓存上限（MiB）。
pub const DEFAULT_CACHE_LIMIT_MB: i64 = 200;
/// 最大缓存上限（MiB）。
pub const MAX_CACHE_LIMIT_MB: i64 = 2048;
/// 单次同步批量入库条数。
pub const SYNC_BATCH_SIZE: usize = 200;
/// 每个文件夹最多同步的邮件头数量。
pub const MAX_HEADERS_PER_FOLDER: usize = 1000;
/// 仅同步最近 N 天的邮件头。
pub const SYNC_LOOKBACK_DAYS: i64 = 30;
/// 单封正文缓存上限（字节）。
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 单个附件上限（字节）。
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// 虚拟后端仅在 debug 构建且显式设置 `ZAOOK_MAIL_FIXTURES=1` 时启用；生产构建拒绝。
pub fn fixtures_enabled() -> bool {
    cfg!(debug_assertions) && std::env::var("ZAOOK_MAIL_FIXTURES").as_deref() == Ok("1")
}

/// 显式禁止虚拟后端的生产环境报错。
pub fn fixtures_forbidden() -> AppError {
    AppError::api(
        axum::http::StatusCode::FORBIDDEN,
        "mail_fixtures_forbidden",
        "虚拟演示后端仅可在开发构建中启用，生产环境禁止使用",
    )
}

static FIXTURE_BACKEND: std::sync::LazyLock<fixtures::FixtureBackend> =
    std::sync::LazyLock::new(fixtures::FixtureBackend::new);

pub fn fixture_backend() -> Option<&'static fixtures::FixtureBackend> {
    fixtures_enabled().then_some(&*FIXTURE_BACKEND)
}

pub struct MailService {
    pub db: Db,
    pub store: store::MailStore,
    pub secrets: SecretStore,
    pub backend: Arc<dyn backend::MailBackend>,
    pub data_dir: PathBuf,
    pub fixtures: bool,
}

impl MailService {
    pub fn for_state(state: &AppState) -> Result<Self, AppError> {
        let data_dir = data_dir_for(state);
        let secrets = SecretStore::open(&data_dir)?;
        Ok(Self::new(state.db.clone(), data_dir, secrets))
    }

    pub(crate) fn new(db: Db, data_dir: PathBuf, secrets: SecretStore) -> Self {
        let fixtures = fixtures_enabled();
        let backend: Arc<dyn backend::MailBackend> = if fixtures {
            Arc::new(FIXTURE_BACKEND.clone())
        } else {
            Arc::new(smtp_client::RealBackend::new(secrets.clone()))
        };
        Self {
            store: store::MailStore::new(db.clone(), data_dir.clone()),
            db,
            secrets,
            backend,
            data_dir,
            fixtures,
        }
    }
}

pub fn data_dir_for(state: &AppState) -> PathBuf {
    state
        .config
        .storage
        .db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("/var/lib/zaook"))
        .to_path_buf()
}

pub fn routes() -> Router<AppState> {
    crate::api::mailagg::routes()
}

/// 在路由初始化时启动后台同步 / 发件队列；同一 AppState 只启动一次。
pub fn ensure_worker(state: &AppState) {
    sync::ensure_worker(state);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod contract;
