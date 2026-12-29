//! 统一应用中心领域模型（V1 落地 Builtin，预留 Apt / Docker / Plugin 契约）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    Builtin,
    Apt,
    Docker,
    Plugin,
}

impl DriverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Apt => "apt",
            Self::Docker => "docker",
            Self::Plugin => "plugin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum Delivery {
    Builtin {
        module_id: String,
    },
    Apt {
        recipe_id: String,
    },
    Docker {
        template_id: String,
    },
    /// V4 第三方插件契约预留位（子进程 + JSON-RPC + 宿主声明式 UI）。
    Plugin {
        plugin_id: String,
        entrypoint: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cardinality {
    Singleton,
    Multiple,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Supported,
    Blocked,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesiredState {
    Enabled,
    Present,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedState {
    Disabled,
    Installed,
    Running,
    Stopped,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
    Disabled,
    Unavailable,
    Unknown,
}

impl HealthStatus {
    pub fn from_module_status(raw: &str) -> Self {
        match raw {
            "healthy" => Self::Healthy,
            "degraded" => Self::Degraded,
            "unhealthy" => Self::Unhealthy,
            "disabled" => Self::Disabled,
            "unavailable" => Self::Unavailable,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    Builtin,
    Managed,
    External,
    Adopted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Queued,
    Running,
    Verifying,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
    NeedsAttention,
}

impl OperationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::NeedsAttention => "needs_attention",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAction {
    Enable,
    Disable,
    Install,
    Uninstall,
    Update,
    Deploy,
    Remove,
    Redeploy,
    Start,
    Stop,
    Restart,
    Adopt,
}

impl AppAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Install => "install",
            Self::Uninstall => "uninstall",
            Self::Update => "update",
            Self::Deploy => "deploy",
            Self::Remove => "remove",
            Self::Redeploy => "redeploy",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Adopt => "adopt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Requirement {
    Module { id: String },
    Capability { id: String },
    Application { id: String },
    Environment { key: String, min: u64 },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRequirements {
    pub min_memory_mb: u32,
    pub recommended_memory_mb: u32,
    pub min_disk_mb: u32,
}

/// 仅描述用户可以填写的值；镜像、环境变量名、挂载目标和命令始终由配方提供。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterSpec {
    pub key: String,
    pub default: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(flatten)]
    pub kind: ParameterKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ParameterKind {
    Text,
    Port { min: u16, max: u16 },
    Password,
    Select { options: Vec<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppVariant {
    pub id: String,
    pub driver: DriverKind,
    pub delivery: Delivery,
    pub supported_os: Vec<String>,
    pub requirements: Vec<Requirement>,
    pub recommends: Vec<String>,
    pub conflicts: Vec<String>,
    pub provides: Vec<String>,
    pub permissions: Vec<String>,
    pub resources: ResourceRequirements,
    pub cardinality: Cardinality,
    /// 该部署方案可选版本（由新到旧）；为空表示无版本选择。
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub parameter_schema: Vec<ParameterSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppDescriptor {
    pub id: String,
    pub module_id: Option<String>,
    pub name: String,
    pub description: String,
    pub category: String,
    pub version: String,
    pub core: bool,
    pub risk: RiskLevel,
    pub tags: Vec<String>,
    pub page_slugs: Vec<String>,
    pub route_prefixes: Vec<String>,
    pub variants: Vec<AppVariant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppHealthView {
    pub status: HealthStatus,
    pub message: String,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInstanceView {
    pub id: String,
    pub app_id: String,
    pub variant_id: String,
    pub display_name: String,
    pub driver: DriverKind,
    pub ownership: Ownership,
    pub desired_state: DesiredState,
    pub observed_state: ObservedState,
    pub health: AppHealthView,
    pub version: String,
    pub config: Value,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSummaryView {
    #[serde(flatten)]
    pub descriptor: AppDescriptor,
    pub availability: Availability,
    pub desired_state: DesiredState,
    pub observed_state: ObservedState,
    pub ownership: Ownership,
    pub health: AppHealthView,
    pub enabled: bool,
    pub instance_count: usize,
    pub primary_instance_id: Option<String>,
    pub available_actions: Vec<AppAction>,
    /// 可安装版本（由新到旧，跨部署方案合并）。
    #[serde(default)]
    pub available_versions: Vec<String>,
    /// 托管实例的可更新版本（APT 候选版本不同，Docker 目标标签严格更新）。
    #[serde(default)]
    pub update_versions: Vec<String>,
    /// 官方更新日志 / 发布说明地址。
    #[serde(default)]
    pub changelog_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppDetailView {
    pub app: AppSummaryView,
    pub instances: Vec<AppInstanceView>,
    pub dependents: Vec<String>,
    pub dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_ui: Option<Value>,
    /// 应用/插件的初始或当前配置（内置模块配置、APT 配方、Docker 模板或插件 manifest）。
    #[serde(default)]
    pub initial_config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityItem {
    pub id: String,
    pub available: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilitySummary {
    pub os: String,
    pub arch: String,
    pub mem_total_mb: u64,
    pub mem_available_mb: u64,
    pub checked_at: i64,
    pub capabilities: Vec<CapabilityItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDescriptor {
    pub id: String,
    pub name: String,
    pub description: String,
    pub modules: Vec<String>,
    pub recommended_apps: Vec<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilesListData {
    pub items: Vec<ProfileDescriptor>,
    pub applied_profile: Option<String>,
    pub profile_configured: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApplyProfileRequest {
    pub profile_id: String,
    #[serde(default)]
    pub modules: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyProfileResult {
    pub profile_id: String,
    pub enabled_modules: Vec<String>,
    pub disabled_modules: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanRequest {
    pub app_id: String,
    #[serde(default)]
    pub variant_id: Option<String>,
    pub action: AppAction,
    #[serde(default)]
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanView {
    pub plan_id: String,
    pub app_id: String,
    pub variant_id: String,
    pub driver: DriverKind,
    pub action: AppAction,
    pub executable: bool,
    pub risk: RiskLevel,
    pub expires_at: i64,
    pub expires_in: i64,
    pub steps: Vec<String>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<String>,
    pub digest: String,
    /// 计划携带的参数（如 Docker 目标版本）。
    #[serde(default)]
    pub parameters: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyPlanRequest {
    pub digest: String,
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyPlanResponse {
    pub operation_id: String,
    pub task_id: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationStepView {
    pub step_index: i64,
    pub name: String,
    pub state: String,
    pub receipt: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationView {
    pub id: String,
    pub plan_id: String,
    pub task_id: String,
    pub app_id: String,
    pub variant_id: String,
    pub action: String,
    pub actor: String,
    pub state: String,
    pub error: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub steps: Vec<OperationStepView>,
}
