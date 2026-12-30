//! 多 Agent 协作工作台：Room = Git worktree = 分支，跨供应商原生会话与合并队列。

use axum::Router;

use crate::api::AppState;

pub mod adapter;
pub mod harness_agy;
pub mod harness_omp;
pub mod merge_queue;
pub mod model;
pub mod orchestrator;
pub mod sandbox;
pub mod store;
pub mod worktree;

/// 工作台开关设置键；默认关闭，需显式开启后才允许执行 Agent。
pub const ENABLED_SETTING_KEY: &str = "agents.enabled";
/// 默认仓库 root（zaook 项目本身）。
pub const DEFAULT_REPO_ROOT: &str = "/root/zaook";
/// 默认 worktree 根目录（位于仓库之外，避免污染 git status）。
pub const DEFAULT_WORKTREE_ROOT: &str = "/root/zaook-worktrees";
/// 默认门禁命令（固定 argv，禁止任意 shell）。
pub const DEFAULT_GATE_COMMAND: &str = "bash scripts/check.sh";
/// `<handoff_context>` UTF-8 硬上限 16 KB。
pub const HANDOFF_LIMIT_BYTES: usize = 16 * 1024;
/// 最大接力跳数。
pub const MAX_RELAY_HOPS: u32 = 4;
/// 单条消息最大派发轮次。
pub const MAX_ROOM_ROUNDS: usize = 16;
/// 单次 Agent 运行超时。
pub const AGENT_TIMEOUT_SECS: u64 = 600;
/// 单成员默认 token 预算（0 表示不限制）。
pub const DEFAULT_BUDGET_TOKENS: i64 = 0;

pub fn routes() -> Router<AppState> {
    crate::agents_api::routes()
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Timeout(String),
}

impl AgentError {
    pub fn api_status(&self) -> axum::http::StatusCode {
        match self {
            Self::Validation(_) => axum::http::StatusCode::BAD_REQUEST,
            Self::NotFound(_) => axum::http::StatusCode::NOT_FOUND,
            Self::Unavailable(_) => axum::http::StatusCode::CONFLICT,
            Self::Timeout(_) => axum::http::StatusCode::GATEWAY_TIMEOUT,
            Self::Io(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation(_) => "agent_validation",
            Self::NotFound(_) => "agent_not_found",
            Self::Unavailable(_) => "agent_unavailable",
            Self::Timeout(_) => "agent_timeout",
            Self::Io(_) => "agent_io",
        }
    }
}

impl From<AgentError> for crate::error::AppError {
    fn from(err: AgentError) -> Self {
        crate::error::AppError::Api {
            status: err.api_status(),
            code: err.code(),
            message: err.to_string(),
            detail: None,
        }
    }
}
