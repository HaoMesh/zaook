//! 统一应用中心核心服务：目录查询、环境能力缓存、Plan -> Apply、Profile 编排与操作持久化。

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::{
    api::AppState,
    apps::{
        apt,
        catalog::{
            OPTIONAL_BUILTIN_MODULES, adapt_module_detail, adapt_module_view, detect_capabilities,
            module_id_from_app_id, profiles,
        },
        docker,
        model::{
            AppAction, AppDetailView, AppHealthView, AppInstanceView, AppSummaryView,
            ApplyPlanRequest, ApplyPlanResponse, ApplyProfileRequest, ApplyProfileResult,
            Availability, CapabilitySummary, DesiredState, DriverKind, HealthStatus, ObservedState,
            OperationState, OperationStepView, OperationView, Ownership, PlanRequest, PlanView,
            ProfilesListData, RiskLevel,
        },
        parameters, plugin,
    },
    audit::write_audit,
    auth::{now_unix, random_hex, sha256_hex},
    db::{AppInstanceRow, AppPlanRow, Db},
    error::AppError,
    modules::Change,
};

const CAPABILITY_CACHE_TTL: Duration = Duration::from_secs(30);
const CAPABILITY_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(3);
const PLAN_TTL_SECS: i64 = 300;

#[derive(Default)]
struct CapabilityCache {
    last_fetched: Option<Instant>,
    value: Option<CapabilitySummary>,
}

const APT_PROBE_TTL: Duration = Duration::from_secs(3);

type AptProbes = Arc<HashMap<String, apt::ProbeInfo>>;
type ProbeCache = Arc<tokio::sync::Mutex<Option<(Instant, AptProbes)>>>;
type OperationLocks = Arc<Mutex<HashMap<&'static str, Arc<tokio::sync::Mutex<()>>>>>;

#[derive(Clone, Default)]
pub struct AppService {
    cap_cache: Arc<Mutex<CapabilityCache>>,
    probe_cache: ProbeCache,
    operation_locks: OperationLocks,
}

fn config_entry(label: &str, value: impl Into<String>) -> Value {
    json!({ "label": label, "value": value.into() })
}

fn config_block(driver: &str, entries: Vec<Value>, raw: Option<Value>) -> Value {
    let mut obj = json!({ "driver": driver, "entries": entries });
    if let Some(raw) = raw {
        obj["config_json"] = raw;
    }
    obj
}

fn join_list(items: &[String]) -> String {
    if items.is_empty() {
        "—".to_string()
    } else {
        items.join(", ")
    }
}

// 计划、详情和实例使用相同的端口键。旧实例可能只保存了主端口。
fn docker_ports<'a>(
    recipe: &'a docker::DockerRecipe,
    params: &'a Value,
) -> impl Iterator<Item = (&'a str, &'static str)> {
    recipe
        .ports
        .iter()
        .enumerate()
        .map(move |(index, &(default, container))| {
            let host = recipe
                .port_key(index)
                .and_then(|key| params.get(key))
                .and_then(Value::as_str)
                .filter(|s| {
                    s.parse::<u16>()
                        .is_ok_and(|port| port >= parameters::PORT_MIN)
                })
                .unwrap_or(default);
            (host, container)
        })
}

fn docker_config(
    recipe: &docker::DockerRecipe,
    probe: &docker::DockerProbe,
    params: &Value,
) -> (Vec<Value>, Value) {
    let tag = if probe.deployed {
        probe.tag.as_deref()
    } else {
        Some(recipe.versions[0])
    };
    let image = tag.map_or_else(
        || recipe.image.to_owned(),
        |tag| format!("{}:{tag}", recipe.image),
    );
    let ports = docker_ports(recipe, params)
        .map(|(host, container)| format!("127.0.0.1:{host} → {container}"))
        .collect::<Vec<_>>()
        .join(", ");
    let volumes = recipe
        .volumes
        .iter()
        .map(|(host, container)| format!("{host} → {container}"))
        .collect::<Vec<_>>()
        .join(", ");
    let env_keys = recipe
        .env
        .iter()
        .map(|(key, _)| (*key).to_string())
        .collect::<Vec<_>>();
    let secrets = recipe
        .secrets
        .iter()
        .map(|key| (*key).to_string())
        .collect::<Vec<_>>();
    let parameter_keys = parameters::docker_schema(recipe)
        .into_iter()
        .map(|spec| spec.key)
        .collect::<Vec<_>>();
    let entries = vec![
        config_entry("镜像", image.clone()),
        config_entry(
            "端口映射",
            if ports.is_empty() {
                "—".to_string()
            } else {
                ports
            },
        ),
        config_entry(
            "数据卷",
            if volumes.is_empty() {
                "—".to_string()
            } else {
                volumes
            },
        ),
        config_entry("环境变量", join_list(&env_keys)),
        config_entry("自动生成密钥", join_list(&secrets)),
        config_entry("部署参数", join_list(&parameter_keys)),
        config_entry("内存上限", recipe.memory.to_string()),
        config_entry(
            "资源需求",
            format!(
                "≥ {} MB 内存 / ≥ {} MB 磁盘",
                recipe.min_memory_mb, recipe.min_disk_mb
            ),
        ),
    ];
    let raw = json!({
        "image": image,
        "ports": docker_ports(recipe, params).map(|(host, container)| json!({ "host": host, "container": container, "bind": "127.0.0.1" })).collect::<Vec<_>>(),
        "volumes": recipe.volumes.iter().map(|(host, container)| json!({ "host": host, "container": container })).collect::<Vec<_>>(),
        "env": recipe.env.iter().map(|(key, value)| json!({ "key": key, "value": value })).collect::<Vec<_>>(),
        "secrets": recipe.secrets,
        "memory": recipe.memory,
    });
    (entries, raw)
}

impl AppService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capabilities(&self, force: bool) -> CapabilitySummary {
        let mut cache = self.cap_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(at), Some(val)) = (cache.last_fetched, cache.value.as_ref()) {
            let ttl = if force {
                CAPABILITY_REFRESH_MIN_INTERVAL
            } else {
                CAPABILITY_CACHE_TTL
            };
            if at.elapsed() < ttl {
                return val.clone();
            }
        }
        let fresh = detect_capabilities();
        cache.last_fetched = Some(Instant::now());
        cache.value = Some(fresh.clone());
        fresh
    }

    async fn invalidate_probe(&self) {
        *self.probe_cache.lock().await = None;
    }

    async fn probe_apt(&self) -> AptProbes {
        let mut cache = self.probe_cache.lock().await;
        if let Some((at, probes)) = cache.as_ref()
            && at.elapsed() < APT_PROBE_TTL
        {
            return Arc::clone(probes);
        }
        let fresh = Arc::new(
            tokio::task::spawn_blocking(apt::probe_all)
                .await
                .unwrap_or_default(),
        );
        *cache = Some((Instant::now(), Arc::clone(&fresh)));
        fresh
    }

    // 同一应用的宿主操作串行执行，避免已确认的旧计划在新计划之后回退版本。
    async fn lock_operation(&self, recipe_id: &'static str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .operation_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            Arc::clone(locks.entry(recipe_id).or_default())
        };
        lock.lock_owned().await
    }

    async fn probe_docker(&self) -> HashMap<String, docker::DockerProbe> {
        tokio::task::spawn_blocking(docker::probe_all)
            .await
            .unwrap_or_default()
    }

    pub async fn list_apps(
        &self,
        state: &AppState,
        include_core: bool,
        include_sample: bool,
    ) -> Result<Vec<AppSummaryView>, AppError> {
        let modules = state.modules.list(state)?;
        let mut items = Vec::with_capacity(modules.len() + apt::recipes().len());
        for m in &modules {
            if m.descriptor.core && !include_core {
                continue;
            }
            if m.descriptor.id == "sample" && !include_sample {
                continue;
            }
            let (summary, _) = adapt_module_view(m);
            items.push(summary);
        }
        let rows = state.db.list_app_instances().await?;
        let (probe, dprobe) = tokio::join!(self.probe_apt(), self.probe_docker());
        let missing_apt = apt::ProbeInfo::default();
        let missing_docker = docker::DockerProbe::default();
        for recipe in apt::recipes() {
            let info = probe.get(recipe.id).unwrap_or(&missing_apt);
            let managed = managed_instance(&rows, &apt::instance_id(recipe)).is_some();
            let (mut summary, _) = apt_summary(recipe, info, managed);
            if let Some(drecipe) = docker::find_recipe(recipe.id) {
                let id = docker::instance_id(drecipe);
                let dp = dprobe.get(&id).unwrap_or(&missing_docker);
                augment_dual_docker(
                    &mut summary,
                    drecipe,
                    dp,
                    managed_instance(&rows, &id).is_some(),
                );
            }
            items.push(summary);
        }
        for recipe in docker::recipes().iter().filter(|r| !docker::is_dual(r)) {
            let id = docker::instance_id(recipe);
            let dp = dprobe.get(&id).unwrap_or(&missing_docker);
            let summary = docker_summary(recipe, dp, managed_instance(&rows, &id).is_some());
            items.push(summary);
        }
        for p in plugin::list_installed() {
            let (summary, _) = plugin_summary(&p);
            items.push(summary);
        }
        Ok(items)
    }

    pub async fn list_instances(
        &self,
        state: &AppState,
        include_core: bool,
    ) -> Result<Vec<AppInstanceView>, AppError> {
        let modules = state.modules.list(state)?;
        let mut items = Vec::new();
        for m in &modules {
            if m.descriptor.core && !include_core {
                continue;
            }
            if m.descriptor.id == "sample" && !m.runtime.enabled {
                continue;
            }
            let (_, instance) = adapt_module_view(m);
            items.push(instance);
        }
        let rows = state.db.list_app_instances().await?;
        let (probe, dprobe) = tokio::join!(self.probe_apt(), self.probe_docker());
        for recipe in apt::recipes() {
            let Some(info) = probe.get(recipe.id).filter(|info| info.installed) else {
                continue;
            };
            let managed = managed_instance(&rows, &apt::instance_id(recipe)).is_some();
            items.extend(apt_summary(recipe, info, managed).1);
        }
        for recipe in docker::recipes() {
            let id = docker::instance_id(recipe);
            let Some(dp) = dprobe.get(&id) else { continue };
            items.extend(docker_detail(recipe, dp, managed_instance(&rows, &id)).1);
        }
        for p in plugin::list_installed() {
            if let (_, Some(instance)) = plugin_summary(&p) {
                items.push(instance);
            }
        }
        Ok(items)
    }

    pub async fn get_app(&self, state: &AppState, app_id: &str) -> Result<AppDetailView, AppError> {
        if let Some(pid) = plugin::plugin_id_from_app_id(app_id) {
            let Some(installed) = plugin::find_installed(pid) else {
                return Err(AppError::api(
                    StatusCode::NOT_FOUND,
                    "app_not_found",
                    "未找到指定插件".to_string(),
                ));
            };
            let (summary, instance) = plugin_summary(&installed);
            let plugin_ui = if installed.enabled {
                let owner = installed.clone();
                match tokio::task::spawn_blocking(move || plugin::invoke(&owner, "ui", json!({})))
                    .await
                {
                    Ok(Ok(ui)) => Some(ui),
                    Ok(Err(err)) => Some(plugin_error_ui(&installed.manifest.name, &err)),
                    Err(e) => Some(plugin_error_ui(
                        &installed.manifest.name,
                        &format!("worker: {e}"),
                    )),
                }
            } else {
                Some(plugin_error_ui(&installed.manifest.name, "插件当前已停用"))
            };
            let manifest = &installed.manifest;
            let entries = vec![
                config_entry("插件 ID", manifest.id.clone()),
                config_entry("版本", manifest.version.clone()),
                config_entry("分类", manifest.category.clone()),
                config_entry("入口程序", manifest.executable.clone()),
                config_entry("声明能力", join_list(&manifest.capabilities)),
                config_entry("已授权能力", join_list(&installed.grants)),
            ];
            let raw = json!({
                "executable": manifest.executable.clone(),
                "capabilities": manifest.capabilities.clone(),
                "grants": installed.grants.clone(),
            });
            return Ok(AppDetailView {
                app: summary,
                instances: instance.into_iter().collect(),
                dependents: Vec::new(),
                dependencies: Vec::new(),
                plugin_ui,
                initial_config: config_block("plugin", entries, Some(raw)),
            });
        }
        if let Some(recipe) = docker::pure_recipe_from_app_id(app_id) {
            let rows = state.db.list_app_instances().await?;
            let id = docker::instance_id(recipe);
            let managed = managed_instance(&rows, &id);
            let mut dprobe = self.probe_docker().await;
            let dp = dprobe.remove(&id).unwrap_or_default();
            let (summary, instance, params) = docker_detail(recipe, &dp, managed);
            let (entries, raw) = docker_config(recipe, &dp, &params);
            return Ok(AppDetailView {
                app: summary,
                instances: instance.into_iter().collect(),
                dependents: Vec::new(),
                dependencies: vec![
                    "cap.docker.api".to_string(),
                    "cap.docker.compose.v2".to_string(),
                ],
                plugin_ui: None,
                initial_config: config_block("docker", entries, Some(raw)),
            });
        }
        if let Some(recipe) = apt::recipe_from_app_id(app_id) {
            let rows = state.db.list_app_instances().await?;
            let managed = managed_instance(&rows, &apt::instance_id(recipe)).is_some();
            let probe = self.probe_apt().await;
            let missing = apt::ProbeInfo::default();
            let info = probe.get(recipe.id).unwrap_or(&missing);
            let (mut summary, instance) = apt_summary(recipe, info, managed);
            let mut instances: Vec<AppInstanceView> = instance.into_iter().collect();
            let ports = recipe
                .ports
                .iter()
                .map(|port| port.to_string())
                .collect::<Vec<_>>();
            let mut entries = vec![
                config_entry("软件包", recipe.package),
                config_entry("systemd 服务", recipe.service.unwrap_or("—")),
                config_entry(
                    "监听端口",
                    if ports.is_empty() {
                        "—".to_string()
                    } else {
                        ports.join(", ")
                    },
                ),
                config_entry(
                    "资源需求",
                    format!(
                        "≥ {} MB 内存 / ≥ {} MB 磁盘",
                        recipe.min_memory_mb, recipe.min_disk_mb
                    ),
                ),
            ];
            let mut raw = json!({
                "package": recipe.package,
                "service": recipe.service,
                "ports": recipe.ports,
                "min_memory_mb": recipe.min_memory_mb,
                "min_disk_mb": recipe.min_disk_mb,
            });
            if let Some(drecipe) = docker::find_recipe(recipe.id) {
                let id = docker::instance_id(drecipe);
                let mut dprobe = self.probe_docker().await;
                let dp = dprobe.remove(&id).unwrap_or_default();
                let docker_managed = managed_instance(&rows, &id);
                augment_dual_docker(&mut summary, drecipe, &dp, docker_managed.is_some());
                let params = if dp.deployed {
                    let (_, instance, params) = docker_detail(drecipe, &dp, docker_managed);
                    instances.extend(instance);
                    params
                } else {
                    Value::Null
                };
                let (dentries, draw) = docker_config(drecipe, &dp, &params);
                for entry in dentries {
                    let label = entry["label"].as_str().unwrap_or("Docker");
                    entries.push(config_entry(
                        &format!("Docker · {label}"),
                        entry["value"].as_str().unwrap_or("—"),
                    ));
                }
                raw["docker"] = draw;
            }
            return Ok(AppDetailView {
                app: summary,
                instances,
                dependents: Vec::new(),
                dependencies: vec!["cap.apt".to_string(), "cap.systemd".to_string()],
                plugin_ui: None,
                initial_config: config_block("apt", entries, Some(raw)),
            });
        }
        let module_id = module_id_from_app_id(app_id).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定应用".to_string(),
            )
        })?;
        let all = state.modules.list(state)?;
        let target = all
            .iter()
            .find(|m| m.descriptor.id == module_id)
            .ok_or_else(|| {
                AppError::api(
                    StatusCode::NOT_FOUND,
                    "app_not_found",
                    "未找到指定应用".to_string(),
                )
            })?;
        Ok(adapt_module_detail(target, &all))
    }

    pub async fn list_profiles(&self, state: &AppState) -> Result<ProfilesListData, AppError> {
        let applied_profile = state.db.get_app_meta("applied_profile").await?;
        let profile_configured = state
            .db
            .get_app_meta("profile_configured")
            .await?
            .as_deref()
            == Some("true");
        Ok(ProfilesListData {
            items: profiles(),
            applied_profile,
            profile_configured,
        })
    }

    pub async fn create_plan(
        &self,
        state: &AppState,
        actor: &str,
        req: PlanRequest,
    ) -> Result<PlanView, AppError> {
        if plugin::plugin_id_from_app_id(&req.app_id).is_some() {
            return self.create_plugin_plan(state, actor, req).await;
        }
        if let Some(recipe) =
            resolve_docker_recipe(&req.app_id, req.action, req.variant_id.as_deref())
        {
            return self.create_docker_plan(state, actor, req, recipe).await;
        }
        if apt::recipe_from_app_id(&req.app_id).is_some() {
            return self.create_sys_plan(state, actor, req).await;
        }
        let module_id = module_id_from_app_id(&req.app_id).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定应用".to_string(),
            )
        })?;
        let variant_id = req.variant_id.unwrap_or_else(|| "builtin".to_string());
        if variant_id != "builtin" {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_variant",
                "当前阶段仅支持内置面板应用方案".to_string(),
            ));
        }
        if !matches!(req.action, AppAction::Enable | AppAction::Disable) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_action",
                "内置面板应用仅支持启用或停用操作".to_string(),
            ));
        }

        let all = state.modules.list(state)?;
        let target = all
            .iter()
            .find(|m| m.descriptor.id == module_id)
            .ok_or_else(|| {
                AppError::api(
                    StatusCode::NOT_FOUND,
                    "app_not_found",
                    "未找到指定应用".to_string(),
                )
            })?;

        let (summary, _) = adapt_module_view(target);
        let mut steps: Vec<String> = Vec::new();
        let mut warnings = Vec::new();
        let mut conflicts = Vec::new();

        match req.action {
            AppAction::Enable => {
                for &dep in target.descriptor.dependencies {
                    let dep_enabled = all
                        .iter()
                        .find(|m| m.descriptor.id == dep)
                        .is_some_and(|m| m.runtime.enabled);
                    if !dep_enabled {
                        conflicts.push(format!("缺少已启用的前置依赖模块：{dep}"));
                    }
                }
                if target.runtime.enabled {
                    warnings.push("该内置应用已处于启用状态".to_string());
                }
                if matches!(summary.descriptor.risk, RiskLevel::Critical) {
                    warnings.push(
                        "该内置应用具备高权限宿主机访问能力，请确认仅在需要时启用".to_string(),
                    );
                }
                if module_id == "docker" {
                    let caps = self.capabilities(false);
                    let has_docker = caps
                        .capabilities
                        .iter()
                        .any(|c| c.id == "cap.docker.api" && c.available);
                    if !has_docker {
                        warnings.push(
                            "当前宿主机未检测到 Docker 引擎，启用容器管理后仍需先安装 Docker 引擎"
                                .to_string(),
                        );
                    }
                }
                steps.push("校验前置依赖与模块配置".to_string());
                steps.push(format!(
                    "启用内置应用「{}」并开放路由",
                    target.descriptor.name
                ));
                steps.push("按需启动模块后台运行时并执行健康检查".to_string());
            }
            AppAction::Disable => {
                if target.descriptor.core {
                    conflicts.push("核心底座模块不可停用".to_string());
                }
                for other in &all {
                    if other.runtime.enabled && other.descriptor.dependencies.contains(&module_id) {
                        conflicts.push(format!(
                            "已启用的「{}」依赖当前应用，请先停用它",
                            other.descriptor.name
                        ));
                    }
                }
                if !target.runtime.enabled {
                    warnings.push("该内置应用已处于停用状态".to_string());
                }
                match module_id {
                    "docker" => warnings.push(
                        "停用容器管理仅关闭面板界面与 API，不会停止或卸载宿主机 Docker 引擎与容器"
                            .to_string(),
                    ),
                    "monitor" => warnings.push(
                        "停用系统监控后将停止历史采样持久化与告警触发，实时指标仍由核心持续采集"
                            .to_string(),
                    ),
                    "terminal" => {
                        warnings.push("停用网页终端后将关闭所有活跃的网页终端会话".to_string())
                    }
                    "agents" => warnings
                        .push("停用多 Agent 协作后将立即关闭工作台与房间广播路由".to_string()),
                    _ => {}
                }
                steps.push("检查反向依赖与核心保护边界".to_string());
                steps.push(format!(
                    "停用内置应用「{}」并关闭路由入口",
                    target.descriptor.name
                ));
                steps.push("停止模块后台采集与活跃会话以释放资源".to_string());
            }
            _ => {}
        }

        let executable = conflicts.is_empty();
        let now = now_unix();
        let expires_at = now + PLAN_TTL_SECS;
        let plan_id = format!("plan_{}", random_hex(8));
        let params_str = req.parameters.to_string();
        let digest = sha256_hex(&format!(
            "{actor}|{}|{variant_id}|{}|{executable}|{params_str}",
            req.app_id,
            req.action.as_str()
        ));

        let view = PlanView {
            plan_id: plan_id.clone(),
            app_id: req.app_id.clone(),
            variant_id: variant_id.clone(),
            driver: DriverKind::Builtin,
            action: req.action,
            executable,
            risk: summary.descriptor.risk,
            expires_at,
            expires_in: PLAN_TTL_SECS,
            steps: steps.clone(),
            warnings: warnings.clone(),
            conflicts: conflicts.clone(),
            digest: digest.clone(),
            parameters: req.parameters.clone(),
        };

        let plan_json = serde_json::to_string(&view)
            .map_err(|e| AppError::Internal(format!("serialize plan: {e}")))?;
        state
            .db
            .insert_app_plan(AppPlanRow {
                id: plan_id,
                actor: actor.to_string(),
                app_id: req.app_id,
                variant_id,
                driver: DriverKind::Builtin.as_str().to_string(),
                action: req.action.as_str().to_string(),
                executable,
                digest,
                plan_json,
                expires_at,
                created_at: now,
            })
            .await?;

        Ok(view)
    }

    pub async fn get_plan(
        &self,
        state: &AppState,
        actor: &str,
        plan_id: &str,
    ) -> Result<PlanView, AppError> {
        let row = state.db.get_app_plan(plan_id).await?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "plan_not_found",
                "未找到指定操作计划".to_string(),
            )
        })?;
        if row.actor != actor {
            return Err(AppError::forbidden(
                "plan_actor_mismatch",
                "无权查看其他用户创建的操作计划".to_string(),
            ));
        }
        let mut view: PlanView = serde_json::from_str(&row.plan_json)
            .map_err(|e| AppError::Internal(format!("decode plan: {e}")))?;
        view.expires_in = (row.expires_at - now_unix()).max(0);
        parameters::redact_parameters(&mut view.parameters);
        Ok(view)
    }

    pub async fn apply_plan(
        &self,
        state: &AppState,
        actor: &str,
        ip: &str,
        plan_id: &str,
        idempotency_key: Option<&str>,
        req: ApplyPlanRequest,
    ) -> Result<ApplyPlanResponse, AppError> {
        let started = Instant::now();
        let idem_key = idempotency_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(ref key) = idem_key
            && let Some(existing) = state
                .db
                .find_app_operation_by_idempotency(actor, key)
                .await?
        {
            if existing.plan_id != plan_id {
                return Err(AppError::api(
                    StatusCode::CONFLICT,
                    "idempotency_key_conflict",
                    "该幂等键已用于其他操作计划".to_string(),
                ));
            }
            return Ok(ApplyPlanResponse {
                operation_id: existing.id,
                task_id: existing.task_id,
                status: existing.state,
            });
        }

        let row = state.db.get_app_plan(plan_id).await?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "plan_not_found",
                "未找到指定操作计划".to_string(),
            )
        })?;
        if row.actor != actor {
            return Err(AppError::forbidden(
                "plan_actor_mismatch",
                "无权执行其他用户创建的操作计划".to_string(),
            ));
        }
        let now = now_unix();
        if now > row.expires_at {
            return Err(AppError::api(
                StatusCode::GONE,
                "plan_expired",
                "操作计划已过期，请重新生成计划".to_string(),
            ));
        }
        if row.digest != req.digest {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "plan_digest_mismatch",
                "操作计划摘要不匹配，请重新生成计划".to_string(),
            ));
        }
        if !row.executable {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "plan_not_executable",
                "该操作计划存在冲突或前置条件未满足，无法执行".to_string(),
            ));
        }
        if !req.confirmed {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "confirmation_required",
                "请先确认操作计划后再执行".to_string(),
            ));
        }
        if state
            .db
            .find_app_operation_by_plan(plan_id)
            .await?
            .is_some()
        {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "plan_already_applied",
                "该操作计划已提交执行，请勿重复提交".to_string(),
            ));
        }

        let plan_view: PlanView = serde_json::from_str(&row.plan_json)
            .map_err(|e| AppError::Internal(format!("decode plan: {e}")))?;
        if row.driver == DriverKind::Plugin.as_str() {
            return self
                .apply_plugin_plan(
                    state,
                    actor,
                    ip,
                    plan_id,
                    &row,
                    &plan_view,
                    idem_key.as_deref(),
                )
                .await;
        }
        if row.driver == DriverKind::Docker.as_str() {
            return self
                .apply_docker_plan(
                    state,
                    actor,
                    ip,
                    plan_id,
                    &row,
                    &plan_view,
                    idem_key.as_deref(),
                )
                .await;
        }
        if row.driver == DriverKind::Apt.as_str() {
            return self
                .apply_sys_plan(
                    state,
                    actor,
                    ip,
                    plan_id,
                    &row,
                    &plan_view,
                    idem_key.as_deref(),
                )
                .await;
        }
        let module_id = module_id_from_app_id(&row.app_id)
            .ok_or_else(|| AppError::Internal("invalid builtin app_id in plan".into()))?
            .to_string();
        let change = match plan_view.action {
            AppAction::Enable => Change::Enable,
            AppAction::Disable => Change::Disable,
            _ => {
                return Err(AppError::api(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "unsupported_action",
                    "当前阶段仅支持内置应用启停".to_string(),
                ));
            }
        };

        let task_title = match plan_view.action {
            AppAction::Enable => format!("启用应用：{}", row.app_id),
            AppAction::Disable => format!("停用应用：{}", row.app_id),
            _ => format!("应用操作：{}", row.app_id),
        };
        let task = state.tasks.start("app_action", task_title, &row.app_id);
        let op_id = format!("op_{}", random_hex(8));
        state
            .db
            .insert_app_operation(
                &op_id,
                plan_id,
                &task.id,
                &row.app_id,
                &row.variant_id,
                &row.action,
                actor,
                OperationState::Running.as_str(),
                idem_key.as_deref(),
                now,
            )
            .await?;

        let steps_init: Vec<OperationStepView> = plan_view
            .steps
            .iter()
            .enumerate()
            .map(|(i, name)| OperationStepView {
                step_index: i as i64,
                name: name.clone(),
                state: "pending".to_string(),
                receipt: String::new(),
                error: String::new(),
            })
            .collect();
        state
            .db
            .replace_app_operation_steps(&op_id, &steps_init)
            .await?;

        state
            .tasks
            .update_progress(&task.id, Some(30), "正在校验依赖并切换模块状态");
        let outcome = state.modules.change(state, &module_id, change).await;
        let finished_at = now_unix();

        let (final_state, err_text, audit_status) = match &outcome {
            Ok(view) => {
                let steps_done: Vec<OperationStepView> = plan_view
                    .steps
                    .iter()
                    .enumerate()
                    .map(|(i, name)| OperationStepView {
                        step_index: i as i64,
                        name: name.clone(),
                        state: "succeeded".to_string(),
                        receipt: format!("health={}", view.health.status),
                        error: String::new(),
                    })
                    .collect();
                let _ = state
                    .db
                    .replace_app_operation_steps(&op_id, &steps_done)
                    .await;
                state
                    .tasks
                    .succeed(&task.id, format!("状态已更新：{}", view.health.message));
                (OperationState::Succeeded.as_str(), String::new(), "success")
            }
            Err(e) => {
                let msg = crate::tasks::failure_text(e);
                let steps_fail: Vec<OperationStepView> = plan_view
                    .steps
                    .iter()
                    .enumerate()
                    .map(|(i, name)| OperationStepView {
                        step_index: i as i64,
                        name: name.clone(),
                        state: if i == 0 { "failed" } else { "cancelled" }.to_string(),
                        receipt: String::new(),
                        error: if i == 0 { msg.clone() } else { String::new() },
                    })
                    .collect();
                let _ = state
                    .db
                    .replace_app_operation_steps(&op_id, &steps_fail)
                    .await;
                state.tasks.fail(&task.id, msg.clone());
                (OperationState::Failed.as_str(), msg, "failure")
            }
        };

        let _ = state
            .db
            .update_app_operation_state(&op_id, final_state, &err_text, finished_at)
            .await;

        let audit_action = match plan_view.action {
            AppAction::Enable => "apps.builtin.enable",
            AppAction::Disable => "apps.builtin.disable",
            _ => "apps.apply",
        };
        let _ = write_audit(
            &state.db,
            actor,
            ip,
            audit_action,
            &row.app_id,
            audit_status,
            &json!({
                "operation_id": op_id,
                "plan_id": plan_id,
                "task_id": task.id,
                "variant": row.variant_id,
                "action": row.action,
                "digest": row.digest,
            }),
            started.elapsed().as_millis() as i64,
        )
        .await;

        outcome?;

        Ok(ApplyPlanResponse {
            operation_id: op_id,
            task_id: task.id,
            status: final_state.to_string(),
        })
    }

    async fn create_sys_plan(
        &self,
        state: &AppState,
        actor: &str,
        mut req: PlanRequest,
    ) -> Result<PlanView, AppError> {
        let recipe = apt::recipe_from_app_id(&req.app_id).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定应用".to_string(),
            )
        })?;
        let variant_id = req.variant_id.unwrap_or_else(|| "apt".to_string());
        if variant_id != "apt" {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_variant",
                "系统软件当前仅支持 apt 部署方案".to_string(),
            ));
        }
        if !matches!(
            req.action,
            AppAction::Install
                | AppAction::Uninstall
                | AppAction::Update
                | AppAction::Start
                | AppAction::Stop
                | AppAction::Restart
        ) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_action",
                "系统软件仅支持安装、卸载、更新与 systemd 服务启停操作".to_string(),
            ));
        }
        if let Err(err) = parameters::validate_apt_parameters(&req.parameters) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                err.code,
                err.message,
            ));
        }
        req.parameters = Value::Null;
        let probe = tokio::task::spawn_blocking(move || apt::probe_one(recipe))
            .await
            .map_err(|e| AppError::Internal(format!("apt probe: {e}")))?;
        let rows = state.db.list_app_instances().await?;
        let managed = managed_instance(&rows, &apt::instance_id(recipe)).is_some();
        let apt_ok = apt::apt_available();
        let root = apt::is_root();
        let systemd = apt::systemd_available();

        let steps = apt_steps(req.action, recipe);
        let mut warnings = Vec::new();
        let mut conflicts = Vec::new();
        if let Some(conflict) = sys_instance_conflict(req.action, &probe, managed) {
            conflicts.push(conflict.to_owned());
        }
        if !apt_ok {
            conflicts.push("未检测到 APT 包管理环境（apt-get/dpkg-query）".to_string());
        }
        if !root {
            conflicts.push("执行系统软件安装、卸载、更新与 systemd 操作需要 root 权限".to_string());
        }
        match req.action {
            AppAction::Install => {
                if recipe.service.is_some() && !systemd {
                    warnings.push("未检测到 systemd 运行时，安装后不会自动启动服务".to_string());
                }
                if matches!(recipe.risk, RiskLevel::Critical) {
                    warnings
                        .push("该软件具备高权限宿主机访问能力，请确认仅在需要时安装".to_string());
                }
                if !recipe.ports.is_empty() {
                    let ports: Vec<String> = recipe.ports.iter().map(u16::to_string).collect();
                    warnings.push(format!("安装并启动后将监听端口：{}", ports.join(", ")));
                }
            }
            AppAction::Update => {
                warnings.push("更新将保留现有配置文件，并尝试重启正在运行的服务".to_string());
            }
            AppAction::Uninstall => {
                warnings
                    .push("卸载将保留配置文件与数据，且不会执行 autoremove 清理依赖".to_string());
                if probe.service_active
                    && let Some(unit) = recipe.service
                {
                    warnings.push(format!("服务 {unit} 将先被停止"));
                }
            }
            AppAction::Start | AppAction::Stop | AppAction::Restart => {
                if recipe.service.is_none() {
                    conflicts.push("该软件未声明 systemd 服务，无法执行服务操作".to_string());
                }
                if recipe.service.is_some() && !systemd {
                    conflicts.push("未检测到 systemd 运行时，无法执行服务操作".to_string());
                }
                if req.action == AppAction::Start && probe.service_active {
                    conflicts.push("服务已在运行中".to_string());
                }
                if req.action == AppAction::Stop && probe.installed && !probe.service_active {
                    conflicts.push("服务当前未运行".to_string());
                }
            }
            _ => {}
        }
        let executable = conflicts.is_empty();
        let now = now_unix();
        let expires_at = now + PLAN_TTL_SECS;
        let plan_id = format!("plan_{}", random_hex(8));
        let params_str = req.parameters.to_string();
        let digest = sha256_hex(&format!(
            "{actor}|{}|{variant_id}|{}|{executable}|{}|{}|{}|{params_str}",
            req.app_id,
            req.action.as_str(),
            probe.installed,
            probe.service_active,
            managed
        ));
        let view = PlanView {
            plan_id: plan_id.clone(),
            app_id: req.app_id.clone(),
            variant_id: variant_id.clone(),
            driver: DriverKind::Apt,
            action: req.action,
            executable,
            risk: recipe.risk,
            expires_at,
            expires_in: PLAN_TTL_SECS,
            steps,
            warnings,
            conflicts,
            digest: digest.clone(),
            parameters: req.parameters,
        };
        let plan_json = serde_json::to_string(&view)
            .map_err(|e| AppError::Internal(format!("serialize plan: {e}")))?;
        state
            .db
            .insert_app_plan(AppPlanRow {
                id: plan_id,
                actor: actor.to_string(),
                app_id: req.app_id,
                variant_id,
                driver: DriverKind::Apt.as_str().to_string(),
                action: req.action.as_str().to_string(),
                executable,
                digest,
                plan_json,
                expires_at,
                created_at: now,
            })
            .await?;
        Ok(view)
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_sys_plan(
        &self,
        state: &AppState,
        actor: &str,
        ip: &str,
        plan_id: &str,
        row: &AppPlanRow,
        plan_view: &PlanView,
        idem_key: Option<&str>,
    ) -> Result<ApplyPlanResponse, AppError> {
        let recipe = apt::recipe_from_app_id(&row.app_id)
            .ok_or_else(|| AppError::Internal("invalid system app_id in plan".into()))?;
        if let Err(err) = parameters::validate_apt_parameters(&plan_view.parameters) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                err.code,
                err.message,
            ));
        }
        let now = now_unix();
        let title = format!("{}：{}", sys_task_title(plan_view.action), recipe.name);
        let task = state.tasks.start("app_system", title, &row.app_id);
        let op_id = format!("op_{}", random_hex(8));
        state
            .db
            .insert_app_operation(
                &op_id,
                plan_id,
                &task.id,
                &row.app_id,
                &row.variant_id,
                &row.action,
                actor,
                OperationState::Running.as_str(),
                idem_key,
                now,
            )
            .await?;
        let steps_init: Vec<OperationStepView> = plan_view
            .steps
            .iter()
            .enumerate()
            .map(|(i, name)| OperationStepView {
                step_index: i as i64,
                name: name.clone(),
                state: "pending".to_string(),
                receipt: String::new(),
                error: String::new(),
            })
            .collect();
        state
            .db
            .replace_app_operation_steps(&op_id, &steps_init)
            .await?;

        let bg_state = state.clone();
        let bg_op = op_id.clone();
        let bg_task = task.id.clone();
        let bg_actor = actor.to_string();
        let bg_ip = ip.to_string();
        let bg_app = row.app_id.clone();
        let bg_plan = plan_id.to_string();
        let action = plan_view.action;
        let started = Instant::now();
        tokio::spawn(async move {
            run_sys_operation(
                bg_state, bg_op, bg_task, bg_actor, bg_ip, bg_app, recipe.id, action, steps_init,
                started, bg_plan,
            )
            .await;
        });
        Ok(ApplyPlanResponse {
            operation_id: op_id,
            task_id: task.id,
            status: OperationState::Running.as_str().to_string(),
        })
    }

    async fn create_docker_plan(
        &self,
        state: &AppState,
        actor: &str,
        mut req: PlanRequest,
        recipe: &'static docker::DockerRecipe,
    ) -> Result<PlanView, AppError> {
        let variant_id = req.variant_id.unwrap_or_else(|| "docker".to_string());
        if variant_id != "docker" {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_variant",
                "Docker 应用仅支持 docker 部署方案".to_string(),
            ));
        }
        if !matches!(
            req.action,
            AppAction::Deploy
                | AppAction::Update
                | AppAction::Remove
                | AppAction::Start
                | AppAction::Stop
                | AppAction::Restart
        ) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_action",
                "Docker 应用仅支持部署、更新、移除与容器启停操作".to_string(),
            ));
        }
        let app_id = docker::app_id_of(recipe);
        let probe = tokio::task::spawn_blocking(move || docker::probe_instance(recipe))
            .await
            .map_err(|e| AppError::Internal(format!("docker probe: {e}")))?;
        let rows = state.db.list_app_instances().await?;
        let managed = managed_instance(&rows, &docker::instance_id(recipe)).is_some();
        let ready = tokio::task::spawn_blocking(docker::docker_ready)
            .await
            .unwrap_or(false);

        let mut warnings = Vec::new();
        let mut conflicts = Vec::new();
        let versioned = matches!(req.action, AppAction::Deploy | AppAction::Update);
        if versioned {
            let mut raw = req.parameters.clone();
            if req.action == AppAction::Update {
                let existing = rows
                    .iter()
                    .find(|row| row.id == docker::instance_id(recipe))
                    .and_then(|row| serde_json::from_str::<Value>(&row.config_json).ok())
                    .and_then(|config| config.get("parameters").cloned());
                raw = parameters::merge_update_parameters(&raw, existing.as_ref());
            }
            match parameters::validate_docker(recipe, req.action, &raw) {
                Ok(validated) => {
                    conflicts.extend(validated.conflicts);
                    req.parameters = validated.value;
                }
                Err(err) => {
                    return Err(AppError::api(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        err.code,
                        err.message,
                    ));
                }
            }
        } else if let Err(err) = parameters::validate_docker(recipe, req.action, &req.parameters) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                err.code,
                err.message,
            ));
        } else {
            req.parameters = Value::Null;
        }
        let target_tag = if versioned {
            let valid = req
                .parameters
                .get("version")
                .and_then(Value::as_str)
                .filter(|tag| recipe.versions.contains(tag));
            if valid.is_none()
                && !conflicts
                    .iter()
                    .any(|conflict| conflict.contains("受控镜像版本"))
            {
                conflicts.push("所选版本不在受控镜像版本列表中".to_string());
            }
            valid
        } else {
            None
        };
        let steps = docker_steps(req.action, recipe, target_tag);
        if !ready {
            conflicts.push("未检测到可用的 Docker 引擎或 Docker Compose V2 插件".to_string());
        }
        if versioned && !docker::validate_recipes() {
            conflicts.push("内置 Docker 应用配方校验失败".to_string());
        }
        let probe = match probe {
            Ok(probe) => {
                if let Some(conflict) =
                    docker_instance_conflict(req.action, &probe, managed, target_tag)
                {
                    conflicts.push(conflict);
                }
                probe
            }
            Err(err) => {
                conflicts.push(err);
                docker::DockerProbe::default()
            }
        };
        match req.action {
            AppAction::Deploy => {
                if !recipe.ports.is_empty() {
                    let ports: Vec<String> = docker_ports(recipe, &req.parameters)
                        .map(|(host, _)| format!("127.0.0.1:{host}"))
                        .collect();
                    warnings.push(format!("部署后仅在本地回环监听：{}", ports.join(", ")));
                }
                if let Some(domain) = req
                    .parameters
                    .get("domain")
                    .and_then(Value::as_str)
                    .filter(|domain| !domain.is_empty())
                {
                    warnings.push(format!(
                        "访问域名已记录为 {domain}，请将反向代理指向本机端口"
                    ));
                }
                warnings.push(format!(
                    "实例目录将创建在 {}，数据与随机密钥文件会保留在该目录",
                    docker::instance_dir(recipe).display()
                ));
                if docker::is_dual(recipe) {
                    warnings.push(
                        "与系统安装方案可共存，但请留意端口与资源占用；移除容器不会删除实例数据"
                            .to_string(),
                    );
                }
            }
            AppAction::Update => {
                warnings.push(
                    "更新将重写 Compose 模板并用新镜像重建容器，保留实例数据与环境变量文件"
                        .to_string(),
                );
            }
            AppAction::Remove => {
                warnings.push(
                    "移除将执行 docker compose down，但会保留实例目录中的数据、配置与密钥文件"
                        .to_string(),
                );
            }
            AppAction::Start | AppAction::Stop | AppAction::Restart => {
                if req.action == AppAction::Start && probe.running {
                    conflicts.push("容器已在运行中".to_string());
                }
                if req.action == AppAction::Stop && probe.deployed && !probe.running {
                    conflicts.push("容器当前未运行".to_string());
                }
            }
            _ => {}
        }
        let executable = conflicts.is_empty();
        let now = now_unix();
        let expires_at = now + PLAN_TTL_SECS;
        let plan_id = format!("plan_{}", random_hex(8));
        let params_str = req.parameters.to_string();
        let digest = sha256_hex(&format!(
            "{actor}|{app_id}|{variant_id}|{}|{executable}|{}|{}|{managed}|{params_str}",
            req.action.as_str(),
            probe.deployed,
            probe.running
        ));
        let stored_view = PlanView {
            plan_id: plan_id.clone(),
            app_id,
            variant_id: variant_id.clone(),
            driver: DriverKind::Docker,
            action: req.action,
            executable,
            risk: recipe.risk,
            expires_at,
            expires_in: PLAN_TTL_SECS,
            steps,
            warnings,
            conflicts,
            digest: digest.clone(),
            parameters: req.parameters,
        };
        let plan_json = serde_json::to_string(&stored_view)
            .map_err(|e| AppError::Internal(format!("serialize plan: {e}")))?;
        state
            .db
            .insert_app_plan(AppPlanRow {
                id: plan_id,
                actor: actor.to_string(),
                app_id: stored_view.app_id.clone(),
                variant_id,
                driver: DriverKind::Docker.as_str().to_string(),
                action: req.action.as_str().to_string(),
                executable,
                digest,
                plan_json,
                expires_at,
                created_at: now,
            })
            .await?;
        let mut response = stored_view;
        parameters::redact_parameters(&mut response.parameters);
        Ok(response)
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_docker_plan(
        &self,
        state: &AppState,
        actor: &str,
        ip: &str,
        plan_id: &str,
        row: &AppPlanRow,
        plan_view: &PlanView,
        idem_key: Option<&str>,
    ) -> Result<ApplyPlanResponse, AppError> {
        let recipe = docker::recipe_for_app(&row.app_id)
            .ok_or_else(|| AppError::Internal("invalid docker app_id in plan".into()))?;
        let resolved =
            parameters::validate_docker_stored(recipe, plan_view.action, &plan_view.parameters)
                .map_err(|err| {
                    AppError::api(StatusCode::UNPROCESSABLE_ENTITY, err.code, err.message)
                })?;
        let now = now_unix();
        let title = if plan_view.action == AppAction::Update {
            format!("更新 Docker 应用：{}", recipe.name)
        } else {
            format!("Docker {}：{}", plan_view.action.as_str(), recipe.name)
        };
        let task = state.tasks.start("app_docker", title, &row.app_id);
        let op_id = format!("op_{}", random_hex(8));
        state
            .db
            .insert_app_operation(
                &op_id,
                plan_id,
                &task.id,
                &row.app_id,
                &row.variant_id,
                &row.action,
                actor,
                OperationState::Running.as_str(),
                idem_key,
                now,
            )
            .await?;
        let steps_init: Vec<OperationStepView> = plan_view
            .steps
            .iter()
            .enumerate()
            .map(|(i, name)| OperationStepView {
                step_index: i as i64,
                name: name.clone(),
                state: "pending".to_string(),
                receipt: String::new(),
                error: String::new(),
            })
            .collect();
        state
            .db
            .replace_app_operation_steps(&op_id, &steps_init)
            .await?;
        let bg_state = state.clone();
        let bg_op = op_id.clone();
        let bg_task = task.id.clone();
        let bg_actor = actor.to_string();
        let bg_ip = ip.to_string();
        let bg_app = row.app_id.clone();
        let bg_plan = plan_id.to_string();
        let action = plan_view.action;
        let bg_params = resolved;
        let started = Instant::now();
        tokio::spawn(async move {
            run_docker_operation(
                bg_state, bg_op, bg_task, bg_actor, bg_ip, bg_app, recipe.id, action, bg_params,
                steps_init, started, bg_plan,
            )
            .await;
        });
        Ok(ApplyPlanResponse {
            operation_id: op_id,
            task_id: task.id,
            status: OperationState::Running.as_str().to_string(),
        })
    }

    async fn create_plugin_plan(
        &self,
        state: &AppState,
        actor: &str,
        req: PlanRequest,
    ) -> Result<PlanView, AppError> {
        let pid = plugin::plugin_id_from_app_id(&req.app_id).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定应用".to_string(),
            )
        })?;
        let installed = plugin::find_installed(pid).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定插件".to_string(),
            )
        })?;
        let variant_id = req.variant_id.unwrap_or_else(|| "plugin".to_string());
        if variant_id != "plugin" {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_variant",
                "插件仅支持 plugin 方案".to_string(),
            ));
        }
        if !matches!(req.action, AppAction::Enable | AppAction::Disable) {
            return Err(AppError::api(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_action",
                "插件仅支持启用或停用操作".to_string(),
            ));
        }
        let steps: Vec<String>;
        let mut warnings = Vec::new();
        let mut conflicts = Vec::new();
        if req.action == AppAction::Enable {
            if installed.enabled {
                conflicts.push("该插件已处于启用状态".to_string());
            }
            steps = vec![
                "校验插件清单、入口文件与已授权能力".to_string(),
                "启用插件并开放宿主声明式界面调用".to_string(),
                "写入审计记录".to_string(),
            ];
            if matches!(
                installed.manifest.risk,
                RiskLevel::High | RiskLevel::Critical
            ) {
                warnings.push("该插件声明为高风险，请确认已审核其代码与能力授权".to_string());
            }
            if !installed.grants.is_empty() {
                warnings.push(format!(
                    "该插件已获授权能力：{}",
                    installed.grants.join(", ")
                ));
            }
        } else {
            if !installed.enabled {
                conflicts.push("该插件当前已停用".to_string());
            }
            steps = vec![
                "校验插件清单与当前启用状态".to_string(),
                "停用插件并关闭宿主界面调用".to_string(),
                "写入审计记录".to_string(),
            ];
        }
        let executable = conflicts.is_empty();
        let now = now_unix();
        let expires_at = now + PLAN_TTL_SECS;
        let plan_id = format!("plan_{}", random_hex(8));
        let params_str = req.parameters.to_string();
        let digest = sha256_hex(&format!(
            "{actor}|{}|{variant_id}|{}|{executable}|{}|{params_str}",
            req.app_id,
            req.action.as_str(),
            installed.enabled
        ));
        let descriptor = plugin::descriptor(&installed);
        let view = PlanView {
            plan_id: plan_id.clone(),
            app_id: req.app_id.clone(),
            variant_id: variant_id.clone(),
            driver: DriverKind::Plugin,
            action: req.action,
            executable,
            risk: descriptor.risk,
            expires_at,
            expires_in: PLAN_TTL_SECS,
            steps: steps.clone(),
            warnings: warnings.clone(),
            conflicts: conflicts.clone(),
            digest: digest.clone(),
            parameters: req.parameters.clone(),
        };
        let plan_json = serde_json::to_string(&view)
            .map_err(|e| AppError::Internal(format!("serialize plan: {e}")))?;
        state
            .db
            .insert_app_plan(AppPlanRow {
                id: plan_id,
                actor: actor.to_string(),
                app_id: req.app_id,
                variant_id,
                driver: DriverKind::Plugin.as_str().to_string(),
                action: req.action.as_str().to_string(),
                executable,
                digest,
                plan_json,
                expires_at,
                created_at: now,
            })
            .await?;
        Ok(view)
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_plugin_plan(
        &self,
        state: &AppState,
        actor: &str,
        ip: &str,
        plan_id: &str,
        row: &AppPlanRow,
        plan_view: &PlanView,
        idem_key: Option<&str>,
    ) -> Result<ApplyPlanResponse, AppError> {
        let started = Instant::now();
        let pid = plugin::plugin_id_from_app_id(&row.app_id)
            .ok_or_else(|| AppError::Internal("invalid plugin app_id in plan".into()))?;
        let installed = plugin::find_installed(pid).ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "app_not_found",
                "未找到指定插件".to_string(),
            )
        })?;
        let enable = plan_view.action == AppAction::Enable;
        let now = now_unix();
        let title = format!(
            "{}插件：{}",
            if enable { "启用" } else { "停用" },
            installed.manifest.name
        );
        let task = state.tasks.start("app_plugin", title, &row.app_id);
        let op_id = format!("op_{}", random_hex(8));
        state
            .db
            .insert_app_operation(
                &op_id,
                plan_id,
                &task.id,
                &row.app_id,
                &row.variant_id,
                &row.action,
                actor,
                OperationState::Running.as_str(),
                idem_key,
                now,
            )
            .await?;
        let mut steps: Vec<OperationStepView> = plan_view
            .steps
            .iter()
            .enumerate()
            .map(|(i, name)| OperationStepView {
                step_index: i as i64,
                name: name.clone(),
                state: "pending".to_string(),
                receipt: String::new(),
                error: String::new(),
            })
            .collect();
        let installed_for_write = installed.clone();
        let outcome =
            tokio::task::spawn_blocking(move || plugin::set_enabled(&installed_for_write, enable))
                .await
                .map_err(|e| format!("worker: {e}"))
                .and_then(|r| r);
        let (final_state, err_text, audit_status) = match outcome {
            Ok(()) => {
                for step in &mut steps {
                    step.state = "succeeded".to_string();
                }
                let last = steps.len().saturating_sub(1);
                if let Some(step) = steps.get_mut(last) {
                    step.receipt = "状态文件已更新并写入审计".to_string();
                }
                let _ = state.db.replace_app_operation_steps(&op_id, &steps).await;
                state.tasks.succeed(
                    &task.id,
                    format!(
                        "插件已{}：{}",
                        if enable { "启用" } else { "停用" },
                        installed.manifest.name
                    ),
                );
                (OperationState::Succeeded.as_str(), String::new(), "success")
            }
            Err(err) => {
                if let Some(step) = steps.first_mut() {
                    step.state = "failed".to_string();
                    step.error = err.clone();
                }
                for step in &mut steps {
                    if step.state == "pending" {
                        step.state = "cancelled".to_string();
                    }
                }
                let _ = state.db.replace_app_operation_steps(&op_id, &steps).await;
                state.tasks.fail(&task.id, err.clone());
                (OperationState::Failed.as_str(), err, "failure")
            }
        };
        let _ = state
            .db
            .update_app_operation_state(&op_id, final_state, &err_text, now_unix())
            .await;
        let audit_action = if enable {
            "apps.plugin.enable"
        } else {
            "apps.plugin.disable"
        };
        let _ = write_audit(
            &state.db,
            actor,
            ip,
            audit_action,
            &row.app_id,
            audit_status,
            &json!({
                "operation_id": op_id,
                "task_id": task.id,
                "plan_id": plan_id,
                "plugin_id": pid,
                "action": row.action,
            }),
            started.elapsed().as_millis() as i64,
        )
        .await;
        if final_state == OperationState::Failed.as_str() {
            return Err(AppError::api(
                StatusCode::INTERNAL_SERVER_ERROR,
                "plugin_state_write_failed",
                err_text,
            ));
        }
        Ok(ApplyPlanResponse {
            operation_id: op_id,
            task_id: task.id,
            status: final_state.to_string(),
        })
    }

    pub async fn get_operation(
        &self,
        state: &AppState,
        op_id: &str,
    ) -> Result<OperationView, AppError> {
        state.db.get_app_operation(op_id).await?.ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "operation_not_found",
                "未找到指定操作记录".to_string(),
            )
        })
    }

    pub async fn apply_profile(
        &self,
        state: &AppState,
        actor: &str,
        ip: &str,
        req: ApplyProfileRequest,
    ) -> Result<ApplyProfileResult, AppError> {
        let started = Instant::now();
        let all_profiles = profiles();
        let profile = all_profiles
            .iter()
            .find(|p| p.id == req.profile_id)
            .ok_or_else(|| {
                AppError::api(
                    StatusCode::BAD_REQUEST,
                    "invalid_profile",
                    "无效的场景预设标识".to_string(),
                )
            })?;

        let target_list: Vec<String> = if profile.id == "custom" {
            let chosen = req.modules.unwrap_or_default();
            for m in &chosen {
                if !OPTIONAL_BUILTIN_MODULES.contains(&m.as_str()) {
                    return Err(AppError::api(
                        StatusCode::BAD_REQUEST,
                        "invalid_profile_module",
                        format!("不支持的可选内置应用：{m}"),
                    ));
                }
            }
            chosen
        } else {
            profile.modules.clone()
        };
        let target_set: HashSet<&str> = target_list.iter().map(String::as_str).collect();

        let mut enabled_modules = Vec::new();
        let mut disabled_modules = Vec::new();
        let mut warnings = Vec::new();

        // monitor 仅负责历史持久化与告警；若目标不包含它，先停用依赖它的 sample 模块避免反向依赖阻塞。
        if !target_set.contains("monitor")
            && state
                .modules
                .view(state, "sample")
                .is_ok_and(|v| v.runtime.enabled)
        {
            let _ = state.modules.change(state, "sample", Change::Disable).await;
        }

        for &module_id in OPTIONAL_BUILTIN_MODULES {
            let current_enabled = state
                .modules
                .view(state, module_id)
                .map(|v| v.runtime.enabled)
                .unwrap_or(false);
            let want = target_set.contains(module_id);
            if want && !current_enabled {
                state
                    .modules
                    .change(state, module_id, Change::Enable)
                    .await?;
                enabled_modules.push(module_id.to_string());
            } else if !want && current_enabled {
                state
                    .modules
                    .change(state, module_id, Change::Disable)
                    .await?;
                disabled_modules.push(module_id.to_string());
            }
        }

        if target_set.contains("docker") {
            let caps = self.capabilities(false);
            let has_docker = caps
                .capabilities
                .iter()
                .any(|c| c.id == "cap.docker.api" && c.available);
            if !has_docker {
                warnings.push(
                    "当前宿主机未检测到 Docker 引擎，后续可在应用中心安装 Docker Engine"
                        .to_string(),
                );
            }
        }

        state
            .db
            .set_app_meta("applied_profile", &profile.id)
            .await?;
        state.db.set_app_meta("profile_configured", "true").await?;

        let _ = write_audit(
            &state.db,
            actor,
            ip,
            "apps.profiles.apply",
            &profile.id,
            "success",
            &json!({
                "enabled": enabled_modules,
                "disabled": disabled_modules,
            }),
            started.elapsed().as_millis() as i64,
        )
        .await;

        Ok(ApplyProfileResult {
            profile_id: profile.id.clone(),
            enabled_modules,
            disabled_modules,
            warnings,
        })
    }
}

fn managed_instance<'a>(rows: &'a [AppInstanceRow], id: &str) -> Option<&'a AppInstanceRow> {
    rows.iter()
        .find(|row| row.id == id && row.ownership == "managed")
}

/// 数据库的 app_id 唯一约束是单实例设计；双模新记录使用实例 ID 作为存储键。
/// 已有记录保留原键。对外目录、计划、操作和审计仍使用统一应用 ID。
async fn save_managed_instance(
    db: &Db,
    mut row: AppInstanceRow,
    existing: Option<&AppInstanceRow>,
) -> Result<(), AppError> {
    if let Some(existing) = existing {
        row.app_id.clone_from(&existing.app_id);
    } else if row.app_id.starts_with("sys.") && docker::recipe_for_app(&row.app_id).is_some() {
        row.app_id.clone_from(&row.id);
    }
    db.upsert_app_instance(row).await
}

fn apt_instance_row(recipe: &apt::Recipe, app_id: &str, version: String) -> AppInstanceRow {
    let now = now_unix();
    AppInstanceRow {
        id: apt::instance_id(recipe),
        app_id: app_id.to_owned(),
        variant_id: "apt".to_string(),
        driver: "apt".to_string(),
        ownership: "managed".to_string(),
        display_name: recipe.name.to_string(),
        version,
        config_json: json!({
            "package": recipe.package,
            "service": recipe.service,
            "ports": recipe.ports,
        })
        .to_string(),
        created_at: now,
        updated_at: now,
    }
}

fn sys_instance_conflict(
    action: AppAction,
    probe: &apt::ProbeInfo,
    managed: bool,
) -> Option<&'static str> {
    if probe.installed && !managed {
        return Some(
            "该软件由宿主机外部安装，未纳入 zaook 托管，当前仅提供只读查看，不支持直接操作",
        );
    }
    if action == AppAction::Install {
        return probe
            .installed
            .then_some("该软件已通过 APT 安装，无需重复安装");
    }
    if !probe.installed {
        return Some(if action == AppAction::Update {
            "该软件尚未安装，无法执行更新"
        } else {
            "该软件尚未安装"
        });
    }
    if action == AppAction::Update {
        if probe.candidate.is_empty() {
            return Some("未检测到可用的候选版本，请先刷新 APT 索引");
        }
        if probe.version.is_empty() {
            return Some("无法确认当前已安装的软件包版本");
        }
        if probe.candidate == probe.version {
            return Some("当前已是最新版本");
        }
    }
    None
}

fn sys_task_title(action: AppAction) -> &'static str {
    match action {
        AppAction::Install => "安装系统软件",
        AppAction::Uninstall => "卸载系统软件",
        AppAction::Update => "更新系统软件",
        AppAction::Start => "启动服务",
        AppAction::Stop => "停止服务",
        AppAction::Restart => "重启服务",
        _ => "系统软件操作",
    }
}

fn sys_audit_action(action: AppAction) -> &'static str {
    match action {
        AppAction::Install => "apps.system.install",
        AppAction::Uninstall => "apps.system.uninstall",
        AppAction::Update => "apps.system.update",
        AppAction::Start => "apps.system.start",
        AppAction::Stop => "apps.system.stop",
        AppAction::Restart => "apps.system.restart",
        _ => "apps.system.action",
    }
}

fn apt_steps(action: AppAction, recipe: &apt::Recipe) -> Vec<String> {
    match action {
        AppAction::Install => vec![
            "校验软件包与系统环境".to_string(),
            "刷新 APT 索引并安装软件包（保留现有配置）".to_string(),
            format!(
                "启用并启动 systemd 服务（{}）",
                recipe.service.unwrap_or("如适用")
            ),
            "登记托管实例并写入审计".to_string(),
        ],
        AppAction::Update => vec![
            "校验已安装版本与候选版本".to_string(),
            format!(
                "升级软件包 {}（apt-get install --only-upgrade，保留现有配置）",
                recipe.package
            ),
            format!(
                "重启正在运行的 systemd 服务（{}）",
                recipe.service.unwrap_or("如适用")
            ),
            "更新托管实例版本并写入审计".to_string(),
        ],
        AppAction::Uninstall => vec![
            "校验软件包与依赖边界".to_string(),
            "停止相关 systemd 服务（如适用）".to_string(),
            "卸载软件包（保留配置与数据，不执行 autoremove）".to_string(),
            "清理托管记录并写入审计".to_string(),
        ],
        AppAction::Start | AppAction::Stop | AppAction::Restart => vec![
            "校验软件包与服务状态".to_string(),
            format!(
                "systemctl {} {}",
                action.as_str(),
                recipe.service.unwrap_or("服务")
            ),
            "登记操作结果并写入审计".to_string(),
        ],
        _ => vec!["执行系统软件操作".to_string()],
    }
}

fn apt_summary(
    recipe: &apt::Recipe,
    probe: &apt::ProbeInfo,
    managed: bool,
) -> (AppSummaryView, Option<AppInstanceView>) {
    let mut descriptor = apt::descriptor(recipe);
    let installed = probe.installed;
    let has_service = recipe.service.is_some();
    let available_versions = if probe.candidate.is_empty() {
        Vec::new()
    } else {
        vec![probe.candidate.clone()]
    };
    let update_versions = if sys_instance_conflict(AppAction::Update, probe, managed).is_none() {
        available_versions.clone()
    } else {
        Vec::new()
    };
    descriptor.version = if installed {
        probe.version.clone()
    } else {
        String::new()
    };
    if let Some(variant) = descriptor.variants.first_mut() {
        variant.versions = available_versions.clone();
    }
    let observed = if !installed {
        ObservedState::Missing
    } else if has_service {
        if probe.service_active {
            ObservedState::Running
        } else {
            ObservedState::Stopped
        }
    } else {
        ObservedState::Installed
    };
    let desired = if installed {
        DesiredState::Present
    } else {
        DesiredState::Absent
    };
    let (status, message) = if !installed {
        (HealthStatus::Unknown, "未安装".to_string())
    } else if has_service && !probe.service_active {
        (
            HealthStatus::Degraded,
            "已安装，但 systemd 服务当前未运行".to_string(),
        )
    } else if probe.version.is_empty() {
        (HealthStatus::Healthy, "已安装".to_string())
    } else {
        (HealthStatus::Healthy, format!("已安装 {}", probe.version))
    };
    let health = AppHealthView {
        status,
        message,
        checked_at: now_unix(),
    };
    let ownership = if installed {
        if managed {
            Ownership::Managed
        } else {
            Ownership::External
        }
    } else {
        Ownership::Managed
    };
    let mut actions = Vec::new();
    if installed {
        // 外部已安装软件默认只读查看，不提供卸载、更新或服务变更，避免擅自杀掉宿主机已有服务。
        if managed {
            if !update_versions.is_empty() {
                actions.push(AppAction::Update);
            }
            actions.push(AppAction::Uninstall);
            if has_service {
                if probe.service_active {
                    actions.push(AppAction::Restart);
                    actions.push(AppAction::Stop);
                } else {
                    actions.push(AppAction::Start);
                    actions.push(AppAction::Restart);
                }
            }
        }
    } else {
        actions.push(AppAction::Install);
    }
    let primary_instance_id = installed.then(|| apt::instance_id(recipe));
    let instance = primary_instance_id.as_ref().map(|id| AppInstanceView {
        id: id.clone(),
        app_id: descriptor.id.clone(),
        variant_id: "apt".to_string(),
        display_name: recipe.name.to_string(),
        driver: DriverKind::Apt,
        ownership,
        desired_state: desired,
        observed_state: observed,
        health: health.clone(),
        version: probe.version.clone(),
        config: json!({
            "package": recipe.package,
            "service": recipe.service,
            "ports": recipe.ports,
        }),
        updated_at: now_unix(),
    });
    let summary = AppSummaryView {
        descriptor,
        availability: Availability::Supported,
        desired_state: desired,
        observed_state: observed,
        ownership,
        health,
        enabled: installed,
        instance_count: usize::from(installed),
        primary_instance_id,
        available_actions: actions,
        available_versions,
        update_versions,
        changelog_url: apt::changelog_url(recipe).to_string(),
    };
    (summary, instance)
}

async fn set_op_step(
    db: &Db,
    op_id: &str,
    steps: &mut [OperationStepView],
    idx: usize,
    state: &str,
    receipt: &str,
    error: &str,
) {
    if let Some(step) = steps.get_mut(idx) {
        step.state = state.to_string();
        if !receipt.is_empty() {
            step.receipt = receipt.to_string();
        }
        step.error = error.to_string();
    }
    let _ = db.replace_app_operation_steps(op_id, steps).await;
}

async fn run_blocking_commands(cmds: Vec<apt::CmdSpec>) -> Result<(), String> {
    if cmds.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || apt::run_commands(&cmds))
        .await
        .map_err(|e| format!("worker: {e}"))?
}

#[allow(clippy::too_many_arguments)]
async fn run_sys_operation(
    state: AppState,
    op_id: String,
    task_id: String,
    actor: String,
    ip: String,
    app_id: String,
    recipe_id: &'static str,
    action: AppAction,
    mut steps: Vec<OperationStepView>,
    started: Instant,
    plan_id: String,
) {
    let Some(recipe) = apt::find_recipe(recipe_id) else {
        let _ = state
            .db
            .update_app_operation_state(
                &op_id,
                OperationState::Failed.as_str(),
                "未知的系统软件配方",
                now_unix(),
            )
            .await;
        state.tasks.fail(&task_id, "未知的系统软件配方");
        return;
    };
    let _app_lock = state.apps.lock_operation(recipe.id).await;
    let mut current: usize = 0;
    let result: Result<(), String> = async {
        set_op_step(&state.db, &op_id, &mut steps, 0, "running", "", "").await;
        state
            .tasks
            .update_progress(&task_id, Some(10), steps[0].name.clone());
        if !apt::apt_available() {
            return Err("未检测到 APT 包管理环境（apt-get/dpkg-query）".to_string());
        }
        if !apt::is_root() {
            return Err("执行系统软件操作需要 root 权限".to_string());
        }
        if matches!(
            action,
            AppAction::Install | AppAction::Uninstall | AppAction::Update
        ) && !apt::validate_recipes()
        {
            return Err("内置软件配方校验失败".to_string());
        }
        let rows = state
            .db
            .list_app_instances()
            .await
            .map_err(|e| e.to_string())?;
        let managed = managed_instance(&rows, &apt::instance_id(recipe));
        let probe = tokio::task::spawn_blocking(move || apt::probe_one(recipe))
            .await
            .map_err(|e| format!("读取当前软件包状态失败：{e}"))?;
        if let Some(conflict) = sys_instance_conflict(action, &probe, managed.is_some()) {
            return Err(conflict.to_owned());
        }
        set_op_step(
            &state.db,
            &op_id,
            &mut steps,
            0,
            "succeeded",
            "环境校验通过",
            "",
        )
        .await;

        match action {
            AppAction::Install => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(30), "正在刷新 APT 索引并安装软件包");
                let apt_cmds: Vec<apt::CmdSpec> = apt::install_commands(recipe)
                    .into_iter()
                    .filter(|c| c.program == "apt-get")
                    .collect();
                run_blocking_commands(apt_cmds).await?;
                // 软件包已安装即登记托管实例，避免后续服务启动失败时丢失归属信息。
                let info = tokio::task::spawn_blocking(move || apt::probe_one(recipe))
                    .await
                    .unwrap_or_default();
                save_managed_instance(
                    &state.db,
                    apt_instance_row(recipe, &app_id, info.version),
                    managed,
                )
                .await
                .map_err(|e| format!("软件包已安装，但登记托管实例失败：{e}"))?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    &format!("软件包 {} 安装完成", recipe.package),
                    "",
                )
                .await;

                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(70), "正在配置 systemd 服务");
                let svc_cmds: Vec<apt::CmdSpec> = apt::install_commands(recipe)
                    .into_iter()
                    .filter(|c| c.program == "systemctl")
                    .collect();
                if svc_cmds.is_empty() {
                    set_op_step(
                        &state.db,
                        &op_id,
                        &mut steps,
                        2,
                        "succeeded",
                        "无需启动 systemd 服务",
                        "",
                    )
                    .await;
                } else {
                    if let Err(err) = run_blocking_commands(svc_cmds).await {
                        set_op_step(&state.db, &op_id, &mut steps, 2, "failed", "", &err).await;
                        return Err(format!("软件包已安装，但启用 systemd 服务失败：{err}"));
                    }
                    set_op_step(
                        &state.db,
                        &op_id,
                        &mut steps,
                        2,
                        "succeeded",
                        "systemd 服务已启用并启动",
                        "",
                    )
                    .await;
                }
                current = 3;
                set_op_step(&state.db, &op_id, &mut steps, 3, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(90), "正在登记托管实例");
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    3,
                    "succeeded",
                    "托管实例与审计记录已写入",
                    "",
                )
                .await;
            }
            AppAction::Update => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(30), "正在升级软件包（保留现有配置）");
                let (upgrade, restart) = apt::update_commands(recipe);
                run_blocking_commands(vec![upgrade]).await?;

                // APT 已完成；即使服务重启失败，也不能丢失已升级的版本和归属。
                let registration: Result<String, String> = async {
                    let info = tokio::task::spawn_blocking(move || apt::probe_one(recipe))
                        .await
                        .map_err(|e| format!("软件包已执行升级，但探测结果失败：{e}"))?;
                    if !info.installed || info.version.is_empty() {
                        return Err("软件包已执行升级，但无法读取已安装版本".to_string());
                    }
                    save_managed_instance(
                        &state.db,
                        apt_instance_row(recipe, &app_id, info.version.clone()),
                        managed,
                    )
                    .await
                    .map_err(|e| format!("软件包已升级，但登记实例版本失败：{e}"))?;
                    Ok(info.version)
                }
                .await;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    &format!("软件包 {} 的 apt-get 升级命令已完成", recipe.package),
                    "",
                )
                .await;

                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(70), "正在尝试重启 systemd 服务");
                let mut restart_error = None;
                let receipt = if let Some(restart) = restart {
                    if let Err(err) = run_blocking_commands(vec![restart]).await {
                        restart_error =
                            Some(format!("软件包已升级，但重启 systemd 服务失败：{err}"));
                    }
                    "systemd 服务已按需重启"
                } else {
                    "无需重启 systemd 服务"
                };
                if let Some(err) = restart_error.as_deref() {
                    set_op_step(&state.db, &op_id, &mut steps, 2, "failed", "", err).await;
                } else {
                    set_op_step(&state.db, &op_id, &mut steps, 2, "succeeded", receipt, "").await;
                }

                current = 3;
                set_op_step(&state.db, &op_id, &mut steps, 3, "running", "", "").await;
                let version = registration.map_err(|err| {
                    if let Some(restart) = &restart_error {
                        format!("{err}；{restart}")
                    } else {
                        err
                    }
                })?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    3,
                    "succeeded",
                    &format!("托管实例版本已登记：{version}"),
                    "",
                )
                .await;
                if let Some(err) = restart_error {
                    return Err(err);
                }
            }
            AppAction::Uninstall => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(25), "正在检查服务与软件包状态");
                let cmds = apt::uninstall_commands(recipe, probe.service_active);
                let sys_cmds: Vec<apt::CmdSpec> = cmds
                    .iter()
                    .filter(|c| c.program == "systemctl")
                    .cloned()
                    .collect();
                let apt_cmds: Vec<apt::CmdSpec> = cmds
                    .into_iter()
                    .filter(|c| c.program == "apt-get")
                    .collect();
                if sys_cmds.is_empty() {
                    set_op_step(
                        &state.db,
                        &op_id,
                        &mut steps,
                        1,
                        "succeeded",
                        "无活跃服务需停止",
                        "",
                    )
                    .await;
                } else {
                    run_blocking_commands(sys_cmds).await?;
                    set_op_step(
                        &state.db,
                        &op_id,
                        &mut steps,
                        1,
                        "succeeded",
                        "systemd 服务已停止",
                        "",
                    )
                    .await;
                }
                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(60), "正在卸载软件包（保留配置与数据）");
                run_blocking_commands(apt_cmds).await?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    2,
                    "succeeded",
                    "软件包已卸载（配置与数据已保留）",
                    "",
                )
                .await;
                current = 3;
                set_op_step(&state.db, &op_id, &mut steps, 3, "running", "", "").await;
                if let Some(row) = managed {
                    state
                        .db
                        .delete_app_instance(&row.app_id)
                        .await
                        .map_err(|e| format!("软件包已卸载，但清理托管记录失败：{e}"))?;
                }
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    3,
                    "succeeded",
                    "托管记录已清理",
                    "",
                )
                .await;
            }
            AppAction::Start | AppAction::Stop | AppAction::Restart => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(40), "正在执行 systemd 服务操作");
                let some_spec = apt::service_command(recipe, action.as_str());
                match some_spec {
                    Some(spec) => {
                        run_blocking_commands(vec![spec]).await?;
                    }
                    None => return Err("该软件未声明 systemd 服务".to_string()),
                }
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    &format!("systemctl {} 执行成功", action.as_str()),
                    "",
                )
                .await;
                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    2,
                    "succeeded",
                    "操作结果已登记",
                    "",
                )
                .await;
            }
            _ => return Err("不支持的系统软件操作".to_string()),
        }
        Ok(())
    }
    .await;

    state.apps.invalidate_probe().await;
    let audit_action = sys_audit_action(action);
    match result {
        Ok(()) => {
            let _ = state
                .db
                .update_app_operation_state(
                    &op_id,
                    OperationState::Succeeded.as_str(),
                    "",
                    now_unix(),
                )
                .await;
            state.tasks.succeed(
                &task_id,
                format!("{} {} 完成", recipe.name, action.as_str()),
            );
            let _ = write_audit(
                &state.db,
                &actor,
                &ip,
                audit_action,
                &app_id,
                "success",
                &json!({
                    "operation_id": op_id,
                    "task_id": task_id,
                    "plan_id": plan_id,
                    "recipe": recipe.id,
                    "package": recipe.package,
                    "action": action.as_str(),
                }),
                started.elapsed().as_millis() as i64,
            )
            .await;
        }
        Err(err) => {
            let idx = current.min(steps.len().saturating_sub(1));
            if let Some(step) = steps.get_mut(idx)
                && step.state != "succeeded"
            {
                step.state = "failed".to_string();
                step.error = err.clone();
            }
            for step in &mut steps {
                if step.state == "pending" || step.state == "running" {
                    step.state = "cancelled".to_string();
                }
            }
            let _ = state.db.replace_app_operation_steps(&op_id, &steps).await;
            let _ = state
                .db
                .update_app_operation_state(
                    &op_id,
                    OperationState::Failed.as_str(),
                    &err,
                    now_unix(),
                )
                .await;
            state.tasks.fail(&task_id, err.clone());
            let _ = write_audit(
                &state.db,
                &actor,
                &ip,
                audit_action,
                &app_id,
                "failure",
                &json!({
                    "operation_id": op_id,
                    "task_id": task_id,
                    "plan_id": plan_id,
                    "recipe": recipe.id,
                    "package": recipe.package,
                    "action": action.as_str(),
                    "error": err,
                }),
                started.elapsed().as_millis() as i64,
            )
            .await;
        }
    }
}

fn resolve_docker_recipe(
    app_id: &str,
    action: AppAction,
    variant_id: Option<&str>,
) -> Option<&'static docker::DockerRecipe> {
    if let Some(recipe) = docker::pure_recipe_from_app_id(app_id) {
        return Some(recipe);
    }
    if matches!(action, AppAction::Deploy | AppAction::Remove)
        || (matches!(action, AppAction::Update | AppAction::Restart)
            && variant_id == Some("docker"))
    {
        return docker::recipe_for_app(app_id);
    }
    None
}

fn docker_instance_conflict(
    action: AppAction,
    probe: &docker::DockerProbe,
    managed: bool,
    target: Option<&str>,
) -> Option<String> {
    if !probe.deployed {
        return match action {
            AppAction::Deploy => None,
            AppAction::Update => Some("该应用尚未部署 Docker 容器实例，无法执行更新".to_string()),
            _ => Some("该应用尚未部署 Docker 容器实例".to_string()),
        };
    }
    if !managed {
        return Some("该容器实例未纳入 zaook 托管，当前仅提供只读查看，不支持直接操作".to_string());
    }
    match action {
        AppAction::Deploy => Some("该应用已部署 Docker 容器实例，无需重复部署".to_string()),
        AppAction::Update => {
            let target = target?;
            let Some(current) = probe.tag.as_deref() else {
                return Some("无法从 Compose 文件确认当前镜像版本，不能执行更新".to_string());
            };
            (!docker::version_gt(target, current))
                .then(|| format!("无法确认目标版本 {target} 严格高于当前版本 {current}"))
        }
        _ => None,
    }
}

fn docker_steps(
    action: AppAction,
    recipe: &docker::DockerRecipe,
    version: Option<&str>,
) -> Vec<String> {
    let image = || {
        version.map_or_else(
            || "未选定的受控镜像".to_string(),
            |tag| format!("{}:{tag}", recipe.image),
        )
    };
    match action {
        AppAction::Deploy => vec![
            "校验 Docker 与 Docker Compose 环境".to_string(),
            "生成实例目录、Compose 模板与随机密钥文件".to_string(),
            format!(
                "按需拉取镜像 {} 并启动容器（docker compose up -d）",
                image()
            ),
            "登记托管实例并写入审计".to_string(),
        ],
        AppAction::Update => vec![
            "校验容器实例状态与目标镜像版本".to_string(),
            format!("按所选版本重写 Compose 模板（{}），保留数据与密钥", image()),
            format!(
                "按需拉取新镜像 {} 并重建容器（docker compose up -d）",
                image()
            ),
            "更新托管实例版本并写入审计".to_string(),
        ],
        AppAction::Remove => vec![
            "校验实例归属与容器状态".to_string(),
            "停止并移除容器（docker compose down，保留数据目录）".to_string(),
            "清理托管记录并写入审计".to_string(),
        ],
        AppAction::Start | AppAction::Stop | AppAction::Restart => vec![
            "校验容器实例状态".to_string(),
            format!("docker compose {} {}", action.as_str(), recipe.id),
            "登记操作结果并写入审计".to_string(),
        ],
        _ => vec!["执行 Docker 应用操作".to_string()],
    }
}

fn docker_audit_action(action: AppAction) -> &'static str {
    match action {
        AppAction::Deploy => "apps.docker.deploy",
        AppAction::Update => "apps.docker.update",
        AppAction::Remove => "apps.docker.remove",
        AppAction::Start => "apps.docker.start",
        AppAction::Stop => "apps.docker.stop",
        AppAction::Restart => "apps.docker.restart",
        _ => "apps.docker.action",
    }
}

fn docker_update_versions(
    recipe: &docker::DockerRecipe,
    probe: &docker::DockerProbe,
    managed: bool,
) -> impl Iterator<Item = &'static str> {
    let current = probe.tag.as_deref().filter(|_| probe.deployed && managed);
    recipe
        .versions
        .iter()
        .copied()
        .filter(move |tag| current.is_some_and(|current| docker::version_gt(tag, current)))
}

fn docker_status(probe: &docker::DockerProbe) -> (ObservedState, AppHealthView) {
    let (observed, status, message) = if !probe.deployed {
        (ObservedState::Missing, HealthStatus::Unknown, "未部署")
    } else if probe.running {
        (ObservedState::Running, HealthStatus::Healthy, "容器运行中")
    } else {
        (
            ObservedState::Stopped,
            HealthStatus::Degraded,
            "容器已部署但当前未运行",
        )
    };
    (
        observed,
        AppHealthView {
            status,
            message: message.to_owned(),
            checked_at: now_unix(),
        },
    )
}

fn docker_summary(
    recipe: &docker::DockerRecipe,
    probe: &docker::DockerProbe,
    managed: bool,
) -> AppSummaryView {
    let mut descriptor = docker::descriptor(recipe);
    let deployed = probe.deployed;
    let current = probe.tag.as_deref().filter(|_| deployed);
    descriptor.version = current.unwrap_or_default().to_owned();
    let available_versions = descriptor.variants[0].versions.clone();
    let update_versions: Vec<String> = docker_update_versions(recipe, probe, managed)
        .map(str::to_owned)
        .collect();
    let (observed, health) = docker_status(probe);
    let desired = if deployed {
        DesiredState::Present
    } else {
        DesiredState::Absent
    };
    let ownership = if deployed && !managed {
        Ownership::External
    } else {
        Ownership::Managed
    };
    let mut actions = Vec::new();
    if deployed {
        if managed {
            if !update_versions.is_empty() {
                actions.push(AppAction::Update);
            }
            actions.push(AppAction::Remove);
            if probe.running {
                actions.push(AppAction::Restart);
                actions.push(AppAction::Stop);
            } else {
                actions.push(AppAction::Start);
                actions.push(AppAction::Restart);
            }
        }
    } else {
        actions.push(AppAction::Deploy);
    }
    let primary_instance_id = deployed.then(|| docker::instance_id(recipe));
    AppSummaryView {
        descriptor,
        availability: Availability::Supported,
        desired_state: desired,
        observed_state: observed,
        ownership,
        health,
        enabled: deployed,
        instance_count: usize::from(deployed),
        primary_instance_id,
        available_actions: actions,
        available_versions,
        update_versions,
        changelog_url: docker::changelog_url(recipe).to_string(),
    }
}

fn docker_detail(
    recipe: &docker::DockerRecipe,
    probe: &docker::DockerProbe,
    row: Option<&AppInstanceRow>,
) -> (AppSummaryView, Option<AppInstanceView>, Value) {
    let summary = docker_summary(recipe, probe, row.is_some());
    let Some(id) = &summary.primary_instance_id else {
        return (summary, None, Value::Null);
    };
    let params = row
        .and_then(|row| serde_json::from_str::<Value>(&row.config_json).ok())
        .and_then(|mut config| config.get_mut("parameters").map(Value::take))
        .unwrap_or_default();
    let current = probe.tag.as_deref();
    let instance = AppInstanceView {
        id: id.clone(),
        app_id: summary.descriptor.id.clone(),
        variant_id: "docker".to_string(),
        display_name: recipe.name.to_string(),
        driver: DriverKind::Docker,
        ownership: summary.ownership,
        desired_state: summary.desired_state,
        observed_state: summary.observed_state,
        health: summary.health.clone(),
        version: current.map_or_else(String::new, |tag| format!("{}:{tag}", recipe.image)),
        config: docker_instance_config(recipe, current, &params),
        updated_at: now_unix(),
    };
    (summary, Some(instance), params)
}

fn docker_instance_row(recipe: &docker::DockerRecipe, app_id: &str, tag: &str) -> AppInstanceRow {
    let params = parameters::DockerParams {
        version: tag.to_string(),
        ..Default::default()
    };
    docker_instance_row_with_params(recipe, app_id, tag, &params)
}

fn docker_instance_row_with_params(
    recipe: &docker::DockerRecipe,
    app_id: &str,
    tag: &str,
    params: &parameters::DockerParams,
) -> AppInstanceRow {
    let now = now_unix();
    AppInstanceRow {
        id: docker::instance_id(recipe),
        app_id: app_id.to_owned(),
        variant_id: "docker".to_string(),
        driver: "docker".to_string(),
        ownership: "managed".to_string(),
        display_name: recipe.name.to_string(),
        version: format!("{}:{tag}", recipe.image),
        config_json: {
            let params = params.public_value();
            let mut config = docker_instance_config(recipe, Some(tag), &params);
            config["parameters"] = params;
            config.to_string()
        },
        created_at: now,
        updated_at: now,
    }
}

fn docker_instance_config(
    recipe: &docker::DockerRecipe,
    tag: Option<&str>,
    params: &Value,
) -> Value {
    json!({
        "template": recipe.id,
        "image": recipe.image,
        "tag": tag,
        "ports": docker_ports(recipe, params).collect::<Vec<_>>(),
        "instance_dir": docker::instance_dir(recipe).display().to_string(),
    })
}

fn augment_dual_docker(
    summary: &mut AppSummaryView,
    recipe: &docker::DockerRecipe,
    probe: &docker::DockerProbe,
    managed: bool,
) {
    // Docker variant 已由 docker_variant 填充；合并到跨方案版本列表。
    for &tag in recipe.versions {
        if !summary
            .available_versions
            .iter()
            .any(|version| version == tag)
        {
            summary.available_versions.push(tag.to_owned());
        }
    }
    if summary.changelog_url.is_empty() {
        summary.changelog_url = docker::changelog_url(recipe).to_string();
    }
    if !probe.deployed {
        summary.available_actions.push(AppAction::Deploy);
        return;
    }

    if managed {
        summary.available_actions.push(AppAction::Remove);
        let mut updates = docker_update_versions(recipe, probe, managed).peekable();
        if updates.peek().is_some() && !summary.available_actions.contains(&AppAction::Update) {
            summary.available_actions.push(AppAction::Update);
        }
        for tag in updates {
            if !summary.update_versions.iter().any(|version| version == tag) {
                summary.update_versions.push(tag.to_owned());
            }
        }
    }
    if summary.instance_count == 0 {
        let (observed, health) = docker_status(probe);
        summary.descriptor.version = probe.tag.as_deref().unwrap_or_default().to_owned();
        summary.primary_instance_id = Some(docker::instance_id(recipe));
        summary.desired_state = DesiredState::Present;
        summary.observed_state = observed;
        summary.ownership = if managed {
            Ownership::Managed
        } else {
            Ownership::External
        };
        summary.health = health;
        summary.enabled = true;
    }
    summary.instance_count += 1;
    summary.descriptor.tags.push(
        if probe.running {
            "Docker容器运行中"
        } else {
            "Docker容器已停止"
        }
        .to_owned(),
    );
}

#[allow(clippy::too_many_arguments)]
async fn run_docker_operation(
    state: AppState,
    op_id: String,
    task_id: String,
    actor: String,
    ip: String,
    app_id: String,
    recipe_id: &'static str,
    action: AppAction,
    params: parameters::DockerParams,
    mut steps: Vec<OperationStepView>,
    started: Instant,
    plan_id: String,
) {
    let Some(recipe) = docker::find_recipe(recipe_id) else {
        let _ = state
            .db
            .update_app_operation_state(
                &op_id,
                OperationState::Failed.as_str(),
                "未知的 Docker 应用模板",
                now_unix(),
            )
            .await;
        state.tasks.fail(&task_id, "未知的 Docker 应用模板");
        return;
    };
    let _app_lock = state.apps.lock_operation(recipe.id).await;
    let resolved_tag: Result<Option<&'static str>, &'static str> =
        if matches!(action, AppAction::Deploy | AppAction::Update) {
            recipe
                .versions
                .iter()
                .copied()
                .find(|tag| *tag == params.version)
                .map(Some)
                .ok_or("所选版本不在受控镜像版本列表中")
        } else {
            Ok(None)
        };
    let mut current: usize = 0;
    let result: Result<(), String> = async {
        set_op_step(&state.db, &op_id, &mut steps, 0, "running", "", "").await;
        state
            .tasks
            .update_progress(&task_id, Some(10), steps[0].name.clone());
        let ready = tokio::task::spawn_blocking(docker::docker_ready)
            .await
            .unwrap_or(false);
        if !ready {
            return Err("未检测到可用的 Docker 引擎或 Docker Compose V2 插件".to_string());
        }
        let target_tag = resolved_tag?;
        if target_tag.is_some() && !docker::validate_recipes() {
            return Err("内置 Docker 应用配方校验失败".to_string());
        }
        let rows = state
            .db
            .list_app_instances()
            .await
            .map_err(|e| e.to_string())?;
        let managed = managed_instance(&rows, &docker::instance_id(recipe));
        let probe = tokio::task::spawn_blocking(move || docker::probe_instance(recipe))
            .await
            .map_err(|e| format!("读取当前容器状态失败：{e}"))??;
        if let Some(conflict) =
            docker_instance_conflict(action, &probe, managed.is_some(), target_tag)
        {
            return Err(conflict);
        }
        set_op_step(
            &state.db,
            &op_id,
            &mut steps,
            0,
            "succeeded",
            "Docker 环境与实例状态校验通过",
            "",
        )
        .await;

        match action {
            AppAction::Deploy | AppAction::Update => {
                let tag = target_tag.expect("deploy and update resolve a controlled tag");
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state.tasks.update_progress(
                    &task_id,
                    Some(25),
                    if action == AppAction::Update {
                        "正在按所选版本重写 Compose 模板（保留数据与密钥）"
                    } else {
                        "正在生成 Compose 模板与随机密钥文件"
                    },
                );
                let app_owned = app_id.clone();
                let prepare_params = params.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    docker::prepare_instance_files_with_params(
                        recipe,
                        &app_owned,
                        tag,
                        &prepare_params,
                    )
                })
                .await
                .map_err(|e| format!("worker: {e}"))??;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    &format!("实例目录：{}", docker::instance_dir(recipe).display()),
                    "",
                )
                .await;
                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                state.tasks.update_progress(
                    &task_id,
                    Some(45),
                    if action == AppAction::Update {
                        "正在拉取新镜像并重建容器"
                    } else {
                        "正在拉取镜像并启动容器"
                    },
                );
                tokio::task::spawn_blocking(move || docker::deploy(recipe, prepared))
                    .await
                    .map_err(|e| format!("worker: {e}"))??;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    2,
                    "succeeded",
                    &format!("docker compose up -d 完成（{}:{}）", recipe.image, tag),
                    "",
                )
                .await;
                current = 3;
                set_op_step(&state.db, &op_id, &mut steps, 3, "running", "", "").await;
                save_managed_instance(
                    &state.db,
                    docker_instance_row_with_params(recipe, &app_id, tag, &params),
                    managed,
                )
                .await
                .map_err(|e| {
                    format!(
                        "容器已按镜像 {}:{tag} 启动，但登记托管实例失败：{e}",
                        recipe.image
                    )
                })?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    3,
                    "succeeded",
                    "托管实例与审计记录已写入",
                    "",
                )
                .await;
            }
            AppAction::Remove => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state.tasks.update_progress(
                    &task_id,
                    Some(40),
                    "正在停止并移除容器（保留实例数据）",
                );
                let recipe_ref = recipe;
                let removed = tokio::task::spawn_blocking(move || docker::remove(recipe_ref))
                    .await
                    .map_err(|e| format!("worker: {e}"))?;
                removed?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    "容器已移除，实例目录中的数据与密钥文件已保留",
                    "",
                )
                .await;
                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                if let Some(row) = managed {
                    state
                        .db
                        .delete_app_instance(&row.app_id)
                        .await
                        .map_err(|e| format!("容器已移除，但清理托管记录失败：{e}"))?;
                }
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    2,
                    "succeeded",
                    "托管记录已清理",
                    "",
                )
                .await;
            }
            AppAction::Start | AppAction::Stop | AppAction::Restart => {
                current = 1;
                set_op_step(&state.db, &op_id, &mut steps, 1, "running", "", "").await;
                state
                    .tasks
                    .update_progress(&task_id, Some(50), "正在执行 docker compose 操作");
                let act = action.as_str().to_string();
                let recipe_ref = recipe;
                let outcome =
                    tokio::task::spawn_blocking(move || docker::compose_action(recipe_ref, &act))
                        .await
                        .map_err(|e| format!("worker: {e}"))?;
                outcome?;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    1,
                    "succeeded",
                    &format!("docker compose {} 执行成功", action.as_str()),
                    "",
                )
                .await;
                current = 2;
                set_op_step(&state.db, &op_id, &mut steps, 2, "running", "", "").await;
                set_op_step(
                    &state.db,
                    &op_id,
                    &mut steps,
                    2,
                    "succeeded",
                    "操作结果已登记",
                    "",
                )
                .await;
            }
            _ => return Err("不支持的 Docker 应用操作".to_string()),
        }
        Ok(())
    }
    .await;

    let audit_action = docker_audit_action(action);
    let audit_parameters = parameters::redacted(&params.to_value());
    match result {
        Ok(()) => {
            let _ = state
                .db
                .update_app_operation_state(
                    &op_id,
                    OperationState::Succeeded.as_str(),
                    "",
                    now_unix(),
                )
                .await;
            state.tasks.succeed(
                &task_id,
                format!("Docker {} {} 完成", recipe.name, action.as_str()),
            );
            let _ = write_audit(
                &state.db,
                &actor,
                &ip,
                audit_action,
                &app_id,
                "success",
                &json!({
                    "operation_id": op_id,
                    "task_id": task_id,
                    "plan_id": plan_id,
                    "template": recipe.id,
                    "image": recipe.image,
                    "tag": resolved_tag.ok().flatten(),
                    "action": action.as_str(),
                    "parameters": audit_parameters.clone(),
                }),
                started.elapsed().as_millis() as i64,
            )
            .await;
        }
        Err(err) => {
            let idx = current.min(steps.len().saturating_sub(1));
            if let Some(step) = steps.get_mut(idx)
                && step.state != "succeeded"
            {
                step.state = "failed".to_string();
                step.error = err.clone();
            }
            for step in &mut steps {
                if step.state == "pending" || step.state == "running" {
                    step.state = "cancelled".to_string();
                }
            }
            let _ = state.db.replace_app_operation_steps(&op_id, &steps).await;
            let _ = state
                .db
                .update_app_operation_state(
                    &op_id,
                    OperationState::Failed.as_str(),
                    &err,
                    now_unix(),
                )
                .await;
            state.tasks.fail(&task_id, err.clone());
            let _ = write_audit(
                &state.db,
                &actor,
                &ip,
                audit_action,
                &app_id,
                "failure",
                &json!({
                    "operation_id": op_id,
                    "task_id": task_id,
                    "plan_id": plan_id,
                    "template": recipe.id,
                    "image": recipe.image,
                    "tag": resolved_tag.ok().flatten(),
                    "action": action.as_str(),
                    "parameters": audit_parameters.clone(),
                    "error": err,
                }),
                started.elapsed().as_millis() as i64,
            )
            .await;
        }
    }
}

fn plugin_error_ui(name: &str, error: &str) -> Value {
    json!({
        "title": name,
        "sections": [{
            "kind": "text",
            "title": "插件界面暂不可用",
            "text": error,
        }],
        "buttons": [],
    })
}

fn plugin_summary(plugin: &plugin::InstalledPlugin) -> (AppSummaryView, Option<AppInstanceView>) {
    let mut descriptor = plugin::descriptor(plugin);
    if let Some(variant) = descriptor.variants.first_mut() {
        variant.versions = vec![plugin.manifest.version.clone()];
    }
    let enabled = plugin.enabled;
    let observed = if enabled {
        ObservedState::Running
    } else {
        ObservedState::Stopped
    };
    let health = AppHealthView {
        status: if enabled {
            HealthStatus::Healthy
        } else {
            HealthStatus::Disabled
        },
        message: if enabled {
            "插件已安装并启用".to_string()
        } else {
            "插件已停用".to_string()
        },
        checked_at: now_unix(),
    };
    let actions = if enabled {
        vec![AppAction::Disable]
    } else {
        vec![AppAction::Enable]
    };
    let instance_id = format!("plugin:{}:default", plugin.manifest.id);
    let summary = AppSummaryView {
        descriptor: descriptor.clone(),
        availability: Availability::Supported,
        desired_state: if enabled {
            DesiredState::Enabled
        } else {
            DesiredState::Absent
        },
        observed_state: observed,
        ownership: Ownership::Managed,
        health: health.clone(),
        enabled,
        instance_count: usize::from(enabled),
        primary_instance_id: enabled.then(|| instance_id.clone()),
        available_actions: actions,
        available_versions: vec![plugin.manifest.version.clone()],
        update_versions: Vec::new(),
        changelog_url: String::new(),
    };
    let instance = enabled.then(|| AppInstanceView {
        id: instance_id,
        app_id: descriptor.id.clone(),
        variant_id: "plugin".to_string(),
        display_name: plugin.manifest.name.clone(),
        driver: DriverKind::Plugin,
        ownership: Ownership::Managed,
        desired_state: DesiredState::Enabled,
        observed_state: observed,
        health,
        version: plugin.manifest.version.clone(),
        config: json!({
            "plugin_id": plugin.manifest.id,
            "entrypoint": plugin.manifest.executable,
            "capabilities": plugin.manifest.capabilities,
            "grants": plugin.grants,
        }),
        updated_at: now_unix(),
    });
    (summary, instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_restart_only_targets_docker_when_explicitly_selected() {
        let restart = |variant| resolve_docker_recipe("sys.nginx", AppAction::Restart, variant);
        assert_eq!(restart(Some("docker")).unwrap().id, "nginx");
        assert!(restart(Some("apt")).is_none());
        assert!(restart(None).is_none());
    }

    #[test]
    fn apt_update_requires_an_installed_managed_package_with_a_different_candidate() {
        let recipe = apt::find_recipe("nginx").unwrap();
        let mut probe = apt::ProbeInfo {
            candidate: "1.26.0-1".to_owned(),
            ..Default::default()
        };
        let (missing, _) = apt_summary(recipe, &probe, false);
        assert!(missing.descriptor.version.is_empty());
        assert_eq!(missing.descriptor.variants[0].versions, ["1.26.0-1"]);
        assert!(missing.update_versions.is_empty());
        assert!(
            sys_instance_conflict(AppAction::Update, &probe, false)
                .unwrap()
                .contains("尚未安装")
        );

        probe.installed = true;
        probe.version = "1.24.0-2".to_owned();
        let (external, _) = apt_summary(recipe, &probe, false);
        assert_eq!(external.descriptor.version, probe.version);
        assert_eq!(external.ownership, Ownership::External);
        assert!(external.update_versions.is_empty());
        assert!(!external.available_actions.contains(&AppAction::Update));
        assert!(
            sys_instance_conflict(AppAction::Update, &probe, false)
                .unwrap()
                .contains("未纳入")
        );

        let (managed, _) = apt_summary(recipe, &probe, true);
        assert_eq!(managed.update_versions, ["1.26.0-1"]);
        assert!(managed.available_actions.contains(&AppAction::Update));
        assert!(sys_instance_conflict(AppAction::Update, &probe, true).is_none());

        probe.candidate.clone_from(&probe.version);
        assert!(
            apt_summary(recipe, &probe, true)
                .0
                .update_versions
                .is_empty()
        );
        assert!(
            sys_instance_conflict(AppAction::Update, &probe, true)
                .unwrap()
                .contains("最新")
        );
        probe.candidate.clear();
        let (unknown, _) = apt_summary(recipe, &probe, true);
        assert!(unknown.descriptor.variants[0].versions.is_empty());
        assert!(unknown.update_versions.is_empty());
        assert!(
            sys_instance_conflict(AppAction::Update, &probe, true)
                .unwrap()
                .contains("候选")
        );
    }

    #[test]
    fn docker_update_uses_the_current_compose_tag_and_rejects_external_instances() {
        let recipe = docker::find_recipe("nginx").unwrap();
        let mut probe = docker::DockerProbe::default();
        let conflict = |probe: &docker::DockerProbe, managed, tag| {
            docker_instance_conflict(AppAction::Update, probe, managed, Some(tag))
        };
        assert!(
            conflict(&probe, false, "1.27-alpine")
                .unwrap()
                .contains("尚未部署")
        );
        assert!(
            docker_summary(recipe, &probe, true)
                .descriptor
                .version
                .is_empty()
        );

        probe.deployed = true;
        assert!(
            conflict(&probe, true, "1.27-alpine")
                .unwrap()
                .contains("Compose")
        );
        let row = docker_instance_row(recipe, "sys.nginx", "1.26-alpine");
        let (unknown, instance, _) = docker_detail(recipe, &probe, Some(&row));
        assert!(unknown.descriptor.version.is_empty());
        assert!(unknown.update_versions.is_empty());
        assert!(instance.unwrap().version.is_empty());

        probe.tag = Some("1.26-alpine".to_string());
        let external = docker_summary(recipe, &probe, false);
        assert_eq!(external.descriptor.version, "1.26-alpine");
        assert!(external.update_versions.is_empty());
        assert!(!external.available_actions.contains(&AppAction::Update));
        assert!(
            conflict(&probe, false, "1.27-alpine")
                .unwrap()
                .contains("未纳入")
        );

        let (managed, instance, _) = docker_detail(recipe, &probe, Some(&row));
        assert_eq!(managed.update_versions, ["1.27-alpine"]);
        assert!(managed.available_actions.contains(&AppAction::Update));
        assert_eq!(instance.unwrap().config["tag"], "1.26-alpine");
        assert!(conflict(&probe, true, "1.27-alpine").is_none());
        assert!(conflict(&probe, true, "1.26-alpine").is_some());
        assert!(conflict(&probe, true, "1.25-alpine").is_some());
    }

    #[test]
    fn mailpit_ports_match_the_saved_instance_and_detail() {
        let recipe = docker::find_recipe("mailpit").unwrap();
        let params = parameters::validate_docker_stored(
            recipe,
            AppAction::Deploy,
            &json!({"port": 18025, "smtp_port": 2525}),
        )
        .unwrap();
        let row =
            docker_instance_row_with_params(recipe, "docker.mailpit", &params.version, &params);
        let probe = docker::DockerProbe {
            deployed: true,
            running: true,
            tag: Some(params.version),
        };
        let (_, instance, saved) = docker_detail(recipe, &probe, Some(&row));
        assert_eq!(
            instance.unwrap().config["ports"],
            json!([["18025", "8025"], ["2525", "1025"]])
        );
        let (_, raw) = docker_config(recipe, &probe, &saved);
        assert_eq!(raw["ports"][1]["host"], "2525");
        let (_, _, params) = docker_detail(recipe, &docker::DockerProbe::default(), Some(&row));
        assert_eq!(
            docker_ports(recipe, &params).collect::<Vec<_>>(),
            recipe.ports
        );
    }

    #[test]
    fn dual_catalog_combines_versions_without_duplicating_actions_or_losing_primary_instance() {
        let apt_recipe = apt::find_recipe("nginx").unwrap();
        let docker_recipe = docker::find_recipe("nginx").unwrap();
        let apt = apt::ProbeInfo {
            installed: true,
            version: "1.24".to_owned(),
            candidate: "1.27-alpine".to_owned(),
            service_active: true,
        };
        let docker = docker::DockerProbe {
            deployed: true,
            running: true,
            tag: Some("1.25-alpine".to_owned()),
        };
        let (mut summary, _) = apt_summary(apt_recipe, &apt, true);
        summary.changelog_url.clear();
        augment_dual_docker(&mut summary, docker_recipe, &docker, true);
        assert_eq!(
            summary.available_versions,
            ["1.27-alpine", "1.26-alpine", "1.25-alpine"]
        );
        assert_eq!(summary.update_versions, ["1.27-alpine", "1.26-alpine"]);
        assert_eq!(
            summary.descriptor.variants[1].versions,
            summary.available_versions
        );
        assert_eq!(
            summary
                .available_actions
                .iter()
                .filter(|&&a| a == AppAction::Update)
                .count(),
            1
        );
        assert_eq!(summary.instance_count, 2);
        assert_eq!(
            summary.primary_instance_id.as_deref(),
            Some("sys:nginx:default")
        );
        assert_eq!(summary.descriptor.version, "1.24");
        assert_eq!(summary.changelog_url, docker::changelog_url(docker_recipe));

        let (mut summary, _) = apt_summary(apt_recipe, &apt::ProbeInfo::default(), false);
        augment_dual_docker(&mut summary, docker_recipe, &docker, true);
        assert_eq!(summary.descriptor.version, "1.25-alpine");
        assert_eq!(
            summary.primary_instance_id.as_deref(),
            Some("docker:nginx:default")
        );
        assert_eq!(summary.observed_state, ObservedState::Running);
        assert!(summary.enabled);
    }

    #[tokio::test]
    async fn dual_records_coexist_with_a_legacy_row_and_delete_only_the_selected_variant() {
        let apt = apt::find_recipe("nginx").unwrap();
        let docker = docker::find_recipe("nginx").unwrap();
        let app_id = "sys.nginx";
        let versions = || {
            (
                apt_instance_row(apt, app_id, "1.24".to_owned()),
                docker_instance_row(docker, app_id, "1.25-alpine"),
            )
        };
        for legacy_is_apt in [true, false] {
            let db = Db::open(std::path::Path::new(":memory:")).unwrap();
            let (apt_row, docker_row) = versions();
            let (first, second) = if legacy_is_apt {
                (apt_row, docker_row)
            } else {
                (docker_row, apt_row)
            };
            let first_id = first.id.clone();
            let second_id = second.id.clone();
            db.upsert_app_instance(first).await.unwrap();
            save_managed_instance(&db, second, None).await.unwrap();

            let rows = db.list_app_instances().await.unwrap();
            let legacy = managed_instance(&rows, &first_id).unwrap();
            let other = managed_instance(&rows, &second_id).unwrap();
            let (apt_row, docker_row) = versions();
            let mut updated = if legacy_is_apt { apt_row } else { docker_row };
            "new-version".clone_into(&mut updated.version);
            save_managed_instance(&db, updated, Some(legacy))
                .await
                .unwrap();
            let rows = db.list_app_instances().await.unwrap();
            assert_eq!(
                managed_instance(&rows, &first_id).unwrap().version,
                "new-version"
            );
            assert!(db.delete_app_instance(&other.app_id).await.unwrap());
            let rows = db.list_app_instances().await.unwrap();
            assert!(managed_instance(&rows, &second_id).is_none());
            assert!(managed_instance(&rows, &first_id).is_some());
        }
    }
}
