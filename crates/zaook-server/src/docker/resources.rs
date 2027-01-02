//! 容器、镜像、网络、卷与清理接口。

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::Path;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::*;
use crate::api::json_body;
use crate::error::AppError;

// ---------------------------------------------------------------------------
// 容器
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct ContainerView {
    pub(super) id: String,
    pub(super) short_id: String,
    pub(super) name: String,
    pub(super) image: String,
    pub(super) image_id: Option<String>,
    pub(super) command: String,
    pub(super) state: String,
    pub(super) status: String,
    pub(super) created_at: String,
    pub(super) ports: String,
    pub(super) project: Option<String>,
    pub(super) service: Option<String>,
    pub(super) workdir: Option<String>,
    pub(super) config_files: Vec<String>,
}

fn json_str<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj.get(key).and_then(Value::as_str).unwrap_or("")
}

fn json_bool(obj: &Value, key: &str) -> bool {
    match obj.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn label_value(labels: &HashMap<String, String>, key: &str) -> Option<String> {
    labels
        .get(key)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

pub(super) fn parse_labels(raw: &str) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    for part in raw.split(',') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        labels.insert(key.to_string(), value.to_string());
    }
    labels
}

fn labels_from_value(value: Option<&Value>) -> HashMap<String, String> {
    match value {
        Some(Value::String(raw)) => parse_labels(raw),
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect(),
        _ => HashMap::new(),
    }
}

pub(super) fn normalize_state(raw: &str) -> String {
    let state = raw.trim().to_ascii_lowercase();
    if state.is_empty() {
        "unknown".to_string()
    } else {
        state
    }
}

pub(super) fn parse_containers(stdout: &str) -> Vec<ContainerView> {
    let mut items = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        let id = json_str(&obj, "ID").trim().to_string();
        if id.is_empty() {
            continue;
        }
        let labels = labels_from_value(obj.get("Labels"));
        let project = label_value(&labels, "com.docker.compose.project");
        let service = label_value(&labels, "com.docker.compose.service");
        let workdir = label_value(&labels, "com.docker.compose.project.working_dir");
        let config_files = label_value(&labels, "com.docker.compose.project.config_files")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let name = json_str(&obj, "Names")
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('/')
            .to_string();
        let image_id = ["ImageID", "ImageId"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        items.push(ContainerView {
            short_id: short_id(&id),
            id,
            name,
            image: json_str(&obj, "Image").to_string(),
            image_id,
            command: json_str(&obj, "Command").to_string(),
            state: normalize_state(json_str(&obj, "State")),
            status: json_str(&obj, "Status").to_string(),
            created_at: json_str(&obj, "CreatedAt").to_string(),
            ports: json_str(&obj, "Ports").to_string(),
            project,
            service,
            workdir,
            config_files,
        });
    }
    items
}

pub(super) async fn containers_list() -> Result<Vec<ContainerView>, AppError> {
    let out = query(&["ps", "-a", "--no-trunc", "--format", JSON]).await?;
    Ok(parse_containers(&out))
}

pub(super) async fn docker_allowed(access: &DockerAccess, ids: &[&str]) -> Result<bool, AppError> {
    for id in ids {
        if crate::resource_scope::is_resource_allowed(
            &access.0.state.db,
            access.0.user_id,
            &access.0.role,
            "docker",
            id,
            "read",
        )
        .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn containers(access: DockerAccess) -> Reply<Items<ContainerView>> {
    let mut items = containers_list().await?;
    if access.0.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            if docker_allowed(&access, &[&item.id, &item.short_id, &item.name]).await? {
                kept.push(item);
            }
        }
        items = kept;
    }
    ok(Items { items })
}

const CONTAINER_ACTIONS: [&str; 6] = ["start", "stop", "restart", "pause", "unpause", "kill"];

pub(super) async fn container_action(
    access: DockerAccess,
    Path(id): Path<String>,
    payload: Payload<Action>,
) -> Reply {
    let body = json_body(payload)?;
    check_id(&id)?;
    let action = body.action.trim().to_ascii_lowercase();
    if !CONTAINER_ACTIONS.contains(&action.as_str()) {
        return Err(bad("invalid_action"));
    }
    let message = match action.as_str() {
        "start" => t!("docker.action_start").to_string(),
        "stop" => t!("docker.action_stop").to_string(),
        "restart" => t!("docker.action_restart").to_string(),
        "pause" => t!("docker.action_pause").to_string(),
        "unpause" => t!("docker.action_unpause").to_string(),
        _ => t!("docker.action_kill").to_string(),
    };
    let audit_action = format!("docker.container.{action}");
    let detail = json!({"action": action.clone()});
    access
        .change(audit_action, id.clone(), detail, async move {
            let out_id = id.clone();
            let out_action = action.clone();
            run(
                command(&[action.as_str(), id.as_str()]),
                ACTION,
                Failure::Command,
            )
            .await?;
            Ok(json!({"id": out_id, "action": out_action, "message": message}))
        })
        .await
}

#[derive(Deserialize)]
pub(super) struct RemoveContainerBody {
    #[serde(default)]
    pub(super) force: bool,
    #[serde(default)]
    pub(super) volumes: bool,
    #[serde(default)]
    pub(super) confirm: bool,
}

pub(super) async fn remove_container(
    access: DockerAccess,
    Path(id): Path<String>,
    payload: Payload<RemoveContainerBody>,
) -> Reply {
    let body = json_body(payload)?;
    check_id(&id)?;
    let detail = json!({"force": body.force, "volumes": body.volumes});
    let force = body.force;
    let volumes = body.volumes;
    let confirmed = body.confirm;
    access
        .change(
            "docker.container.remove".into(),
            id.clone(),
            detail,
            async move {
                confirm(confirmed)?;
                let out_id = id.clone();
                let mut args: Vec<&str> = vec!["rm"];
                if force {
                    args.push("-f");
                }
                if volumes {
                    args.push("-v");
                }
                args.push(id.as_str());
                run(command(&args), ACTION, Failure::Command).await?;
                Ok(json!({"id": out_id, "message": t!("docker.container_removed").to_string()}))
            },
        )
        .await
}

// ---------------------------------------------------------------------------
// 镜像
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct ImageView {
    pub(super) id: String,
    pub(super) short_id: String,
    pub(super) tags: Vec<String>,
    pub(super) dangling: bool,
    pub(super) size: String,
    pub(super) created: String,
    pub(super) created_at: String,
}

pub(super) fn parse_images(stdout: &str) -> Vec<ImageView> {
    let mut map: BTreeMap<String, ImageView> = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        let id = json_str(&obj, "ID").trim();
        if id.is_empty() {
            continue;
        }
        let size = {
            let size = json_str(&obj, "Size");
            if size.is_empty() {
                json_str(&obj, "VirtualSize")
            } else {
                size
            }
        };
        let created = json_str(&obj, "CreatedSince");
        let created_at = json_str(&obj, "CreatedAt");
        let entry = map.entry(id.to_string()).or_insert_with(|| ImageView {
            id: id.to_string(),
            short_id: short_id(id),
            tags: Vec::new(),
            dangling: false,
            size: size.to_string(),
            created: created.to_string(),
            created_at: created_at.to_string(),
        });
        if entry.size.is_empty() {
            entry.size = size.to_string();
        }
        if entry.created.is_empty() {
            entry.created = created.to_string();
        }
        if entry.created_at.is_empty() {
            entry.created_at = created_at.to_string();
        }
        let repository = json_str(&obj, "Repository");
        let tag = json_str(&obj, "Tag");
        if !repository.is_empty() && !tag.is_empty() && repository != "<none>" && tag != "<none>" {
            let reference = format!("{repository}:{tag}");
            if !entry.tags.contains(&reference) {
                entry.tags.push(reference);
            }
        }
    }
    let mut items: Vec<ImageView> = map
        .into_values()
        .map(|mut image| {
            image.tags.sort();
            image.dangling = image.tags.is_empty();
            image
        })
        .collect();
    items.sort_by(|a, b| {
        a.dangling
            .cmp(&b.dangling)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    items
}

pub(super) async fn images(access: DockerAccess) -> Reply<Items<ImageView>> {
    let out = query(&["images", "-a", "--no-trunc", "--format", JSON]).await?;
    let mut items = parse_images(&out);
    if access.0.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            let mut mut_ids: Vec<&str> = vec![&item.id, &item.short_id];
            mut_ids.extend(item.tags.iter().map(String::as_str));
            if docker_allowed(&access, &mut_ids).await? {
                kept.push(item);
            }
        }
        items = kept;
    }
    ok(Items { items })
}

fn valid_image_ref(id: &str, max_len: usize) -> bool {
    id.len() <= max_len
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/' | b'@')
        })
}

pub(super) fn check_image_ref(id: &str) -> Result<(), AppError> {
    if valid_image_ref(id, 256) {
        Ok(())
    } else {
        Err(bad("docker_invalid_id"))
    }
}

pub(super) fn check_pull_image(image: &str) -> Result<(), AppError> {
    if valid_image_ref(image, 200) {
        Ok(())
    } else {
        Err(bad("docker_invalid_image"))
    }
}

#[derive(Deserialize)]
pub(super) struct PullImageBody {
    image: String,
}

pub(super) async fn pull(bin: &OsStr, image: &str) -> Result<Value, AppError> {
    let out = run(
        command_with(bin, &["pull", image]),
        Duration::from_secs(180),
        Failure::Command,
    )
    .await?;
    Ok(json!({"image": image, "message": out.message()}))
}

pub(super) async fn pull_image(access: DockerAccess, payload: Payload<PullImageBody>) -> Reply {
    let PullImageBody { image } = json_body(payload)?;
    check_pull_image(&image)?;
    let tasks = access.0.state.tasks.clone();
    let task = tasks.start("docker_pull", t!("tasks.title_docker_pull"), image.clone());
    access
        .change(
            "docker.image.pull".into(),
            image.clone(),
            json!({}),
            async move {
                let result = pull(&binary(), &image).await;
                match &result {
                    Ok(_) => tasks.succeed(
                        &task.id,
                        t!("tasks.docker_pull_done", image = image.clone()),
                    ),
                    Err(error) => tasks.fail(&task.id, crate::tasks::failure_text(error)),
                }
                result
            },
        )
        .await
}

#[derive(Deserialize)]
pub(super) struct RemoveImageBody {
    #[serde(default)]
    pub(super) force: bool,
    #[serde(default)]
    pub(super) confirm: bool,
}

pub(super) async fn remove_image(
    access: DockerAccess,
    Path(id): Path<String>,
    payload: Payload<RemoveImageBody>,
) -> Reply {
    let body = json_body(payload)?;
    check_image_ref(&id)?;
    let detail = json!({"force": body.force});
    let force = body.force;
    let confirmed = body.confirm;
    access
        .change(
            "docker.image.remove".into(),
            id.clone(),
            detail,
            async move {
                confirm(confirmed)?;
                let out_id = id.clone();
                let mut args: Vec<&str> = vec!["rmi"];
                if force {
                    args.push("-f");
                }
                args.push(id.as_str());
                run(command(&args), ACTION, Failure::ImageRemove).await?;
                Ok(json!({"id": out_id, "message": t!("docker.image_removed").to_string()}))
            },
        )
        .await
}

// ---------------------------------------------------------------------------
// 网络
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct NetworkView {
    pub(super) id: String,
    pub(super) short_id: String,
    pub(super) name: String,
    pub(super) driver: String,
    pub(super) scope: String,
    pub(super) internal: bool,
    pub(super) ipv6: bool,
    pub(super) containers: u64,
}

pub(super) fn parse_networks(stdout: &str) -> Vec<NetworkView> {
    let mut items = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        let id = json_str(&obj, "ID").trim();
        if id.is_empty() {
            continue;
        }
        items.push(NetworkView {
            id: id.to_string(),
            short_id: short_id(id),
            name: json_str(&obj, "Name").to_string(),
            driver: json_str(&obj, "Driver").to_string(),
            scope: json_str(&obj, "Scope").to_string(),
            internal: json_bool(&obj, "Internal"),
            ipv6: json_bool(&obj, "IPv6"),
            containers: 0,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    items
}

fn parse_network_counts(stdout: &str) -> HashMap<String, u64> {
    let mut counts = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let (Some(id), Some(count)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(count) = count.parse::<u64>() else {
            continue;
        };
        counts.insert(id.to_string(), count);
        counts.insert(short_id(id), count);
    }
    counts
}

pub(super) async fn networks(access: DockerAccess) -> Reply<Items<NetworkView>> {
    let out = query(&["network", "ls", "--format", JSON]).await?;
    let mut items = parse_networks(&out);
    if !items.is_empty() {
        let mut args: Vec<String> = vec![
            "network".into(),
            "inspect".into(),
            "--format".into(),
            "{{.Id}} {{len .Containers}}".into(),
        ];
        args.extend(items.iter().map(|network| network.id.clone()));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Ok(inspect) = query(&refs).await {
            let counts = parse_network_counts(&inspect);
            for network in &mut items {
                if let Some(count) = counts
                    .get(&network.id)
                    .or_else(|| counts.get(&network.short_id))
                {
                    network.containers = *count;
                }
            }
        }
    }
    if access.0.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            if docker_allowed(&access, &[&item.id, &item.short_id, &item.name]).await? {
                kept.push(item);
            }
        }
        items = kept;
    }
    ok(Items { items })
}

#[derive(Deserialize)]
pub(super) struct ConfirmBody {
    #[serde(default)]
    pub(super) confirm: bool,
}

pub(super) async fn remove_network(
    access: DockerAccess,
    Path(id): Path<String>,
    payload: Payload<ConfirmBody>,
) -> Reply {
    let body = json_body(payload)?;
    check_id(&id)?;
    let confirmed = body.confirm;
    let detail = json!({"id": id.clone()});
    access
        .change(
            "docker.network.remove".into(),
            id.clone(),
            detail,
            async move {
                confirm(confirmed)?;
                let out_id = id.clone();
                run(
                    command(&["network", "rm", id.as_str()]),
                    ACTION,
                    Failure::Command,
                )
                .await?;
                Ok(json!({"id": out_id, "message": t!("docker.network_removed").to_string()}))
            },
        )
        .await
}

// ---------------------------------------------------------------------------
// 卷
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct VolumeView {
    pub(super) name: String,
    pub(super) driver: String,
    pub(super) mountpoint: String,
    pub(super) dangling: bool,
    pub(super) created_at: String,
}

pub(super) fn parse_volumes(stdout: &str, dangling: &HashSet<String>) -> Vec<VolumeView> {
    let mut map: BTreeMap<String, VolumeView> = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        let name = json_str(&obj, "Name").trim();
        if name.is_empty() {
            continue;
        }
        map.entry(name.to_string()).or_insert_with(|| VolumeView {
            name: name.to_string(),
            driver: json_str(&obj, "Driver").to_string(),
            mountpoint: json_str(&obj, "Mountpoint").to_string(),
            dangling: dangling.contains(name),
            created_at: json_str(&obj, "CreatedAt").to_string(),
        });
    }
    map.into_values().collect()
}

fn dangling_set(stdout: &str) -> HashSet<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

pub(super) async fn volumes(access: DockerAccess) -> Reply<Items<VolumeView>> {
    let (list, dangling) = tokio::join!(
        query(&["volume", "ls", "--format", JSON]),
        query(&["volume", "ls", "-f", "dangling=true", "-q"]),
    );
    let list = list?;
    let dangling = dangling_set(&dangling.unwrap_or_default());
    let mut items = parse_volumes(&list, &dangling);
    if access.0.role != "admin" {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            if docker_allowed(&access, &[&item.name]).await? {
                kept.push(item);
            }
        }
        items = kept;
    }
    ok(Items { items })
}

pub(super) async fn remove_volume(
    access: DockerAccess,
    Path(name): Path<String>,
    payload: Payload<ConfirmBody>,
) -> Reply {
    let body = json_body(payload)?;
    check_id(&name)?;
    let confirmed = body.confirm;
    let detail = json!({"name": name.clone()});
    access
        .change(
            "docker.volume.remove".into(),
            name.clone(),
            detail,
            async move {
                confirm(confirmed)?;
                let out_name = name.clone();
                run(
                    command(&["volume", "rm", name.as_str()]),
                    ACTION,
                    Failure::Command,
                )
                .await?;
                Ok(json!({"name": out_name, "message": t!("docker.volume_removed").to_string()}))
            },
        )
        .await
}

pub(super) async fn volume_prune(access: DockerAccess, payload: Payload<ConfirmBody>) -> Reply {
    let body = json_body(payload)?;
    let confirmed = body.confirm;
    access
        .change(
            "docker.volume.prune".into(),
            "volumes".into(),
            json!({"scope": "volumes"}),
            async move {
                confirm(confirmed)?;
                let out = run(
                    command(&["volume", "prune", "-f"]),
                    ACTION,
                    Failure::Command,
                )
                .await?;
                Ok(json!({"scope": "volumes", "message": out.message()}))
            },
        )
        .await
}

// ---------------------------------------------------------------------------
// 清理
// ---------------------------------------------------------------------------

const PRUNE_IMAGES: &[&str] = &["image", "prune", "-f"];
const PRUNE_CONTAINERS: &[&str] = &["container", "prune", "-f"];
const PRUNE_VOLUMES: &[&str] = &["volume", "prune", "-f"];
const PRUNE_NETWORKS: &[&str] = &["network", "prune", "-f"];
const PRUNE_BUILD_CACHE: &[&str] = &["builder", "prune", "-f"];

pub(super) fn prune_args(scope: &str) -> Result<&'static [&'static str], AppError> {
    match scope {
        "images" => Ok(PRUNE_IMAGES),
        "containers" => Ok(PRUNE_CONTAINERS),
        "volumes" => Ok(PRUNE_VOLUMES),
        "networks" => Ok(PRUNE_NETWORKS),
        "build_cache" => Ok(PRUNE_BUILD_CACHE),
        _ => Err(bad("docker_invalid_scope")),
    }
}

#[derive(Deserialize)]
pub(super) struct PruneBody {
    pub(super) scope: String,
    #[serde(default)]
    pub(super) confirm: bool,
    #[serde(default)]
    pub(super) all: bool,
    #[serde(default)]
    pub(super) until: Option<String>,
}

pub(super) fn prune_filter(until: Option<&str>) -> Result<Option<&'static str>, AppError> {
    let Some(value) = until.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match value {
        "24h" => Ok(Some("until=24h")),
        "72h" => Ok(Some("until=72h")),
        "168h" => Ok(Some("until=168h")),
        "720h" => Ok(Some("until=720h")),
        _ => Err(bad("docker_invalid_scope")),
    }
}

/// 构造真实 docker prune 参数；`all` 与 `until` 仅作用于后端白名单内的 scope。
pub(super) fn prune_command_args(
    scope: &str,
    all: bool,
    until: Option<&str>,
) -> Result<Vec<&'static str>, AppError> {
    let mut parts = prune_args(scope)?.to_vec();
    let filter = prune_filter(until)?;
    if all && matches!(scope, "images" | "build_cache") {
        parts.push("--all");
    }
    if let Some(filter) = filter {
        parts.push("--filter");
        parts.push(filter);
    }
    Ok(parts)
}

fn reclaimed_from(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.split_once("Total reclaimed space:"))
        .map(|(_, tail)| tail.trim())
        .filter(|tail| !tail.is_empty())
}

pub(super) async fn prune(access: DockerAccess, payload: Payload<PruneBody>) -> Reply {
    let body = json_body(payload)?;
    let scope = body.scope.trim().to_string();
    let args = prune_command_args(&scope, body.all, body.until.as_deref())?;
    let confirmed = body.confirm;
    let action = format!("docker.{scope}.prune");
    let detail = json!({"scope": scope.clone(), "all": body.all, "until": body.until});
    let out_scope = scope.clone();
    access
        .change(action, scope, detail, async move {
            confirm(confirmed)?;
            let out = run(command(&args), ACTION, Failure::Command).await?;
            let reclaimed = reclaimed_from(&out.stdout).unwrap_or("").to_string();
            Ok(json!({"scope": out_scope, "message": out.message(), "reclaimed": reclaimed}))
        })
        .await
}

// ---------------------------------------------------------------------------
// 概览
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(super) struct DiskUsage {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) total_count: u64,
    pub(super) active: u64,
    pub(super) size: String,
    pub(super) reclaimable: String,
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn value_to_u64(value: &Value) -> u64 {
    match value {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

pub(super) fn parse_disk_usage(stdout: &str) -> Vec<DiskUsage> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(map) = obj.as_object() else {
            continue;
        };
        let mut lowered: HashMap<String, &Value> = HashMap::new();
        for (key, value) in map {
            lowered.insert(key.to_ascii_lowercase().replace('_', ""), value);
        }
        let field = |keys: &[&str]| -> Option<&Value> {
            keys.iter().find_map(|key| lowered.get(*key).copied())
        };
        let kind = field(&["type"]).map(value_to_string).unwrap_or_default();
        if kind.is_empty() {
            continue;
        }
        out.push(DiskUsage {
            kind,
            total_count: field(&["totalcount", "total"])
                .map(value_to_u64)
                .unwrap_or(0),
            active: field(&["active"]).map(value_to_u64).unwrap_or(0),
            size: field(&["size", "totalsize"])
                .map(value_to_string)
                .unwrap_or_default(),
            reclaimable: field(&["reclaimable", "reclaimablesize"])
                .map(value_to_string)
                .unwrap_or_default(),
        });
    }
    out
}

struct VersionParts {
    server_version: String,
    api_version: Option<String>,
    os: Option<String>,
    arch: Option<String>,
}

fn parse_docker_version(stdout: &str) -> Option<VersionParts> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    let server = value.get("Server")?;
    if !server.is_object() {
        return None;
    }
    let server_version = server
        .get("Version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if server_version.is_empty() {
        return None;
    }
    let client = value.get("Client");
    let pick = |key: &str| -> Option<String> {
        server
            .get(key)
            .and_then(Value::as_str)
            .or_else(|| client.and_then(|c| c.get(key)).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let api_version = pick("ApiVersion");
    let os = server
        .get("Os")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            server
                .get("OsVersion")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            client
                .and_then(|c| c.get("Os"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    let arch = pick("Arch");
    Some(VersionParts {
        server_version,
        api_version,
        os,
        arch,
    })
}

fn parse_compose_version(stdout: &str) -> Option<String> {
    let text = stdout.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        let version = value
            .get("version")
            .or_else(|| value.get("Version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        return Some(version.trim_start_matches('v').to_string());
    }
    let token = text.split_whitespace().last()?;
    Some(token.trim_start_matches('v').to_string())
}

fn count_lines(text: &str) -> usize {
    text.lines().filter(|line| !line.trim().is_empty()).count()
}

fn unique_lines(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<HashSet<_>>()
        .len()
}

fn unavailable_summary(missing: bool) -> Value {
    json!({
        "available": false,
        "message": unavailable_message(missing),
        "server_version": Value::Null,
        "api_version": Value::Null,
        "compose_version": Value::Null,
        "os": Value::Null,
        "arch": Value::Null,
        "containers": {"total": 0, "running": 0, "paused": 0, "stopped": 0},
        "images": {"total": 0},
        "volumes": {"total": 0},
        "networks": {"total": 0},
        "disk_usage": [],
    })
}

pub(super) async fn summary(_access: FileAccess) -> Reply {
    let version = match run(
        command(&["version", "--format", JSON]),
        QUERY,
        Failure::Command,
    )
    .await
    {
        Ok(out) => match parse_docker_version(&out.stdout) {
            Some(version) => version,
            None => return ok(unavailable_summary(false)),
        },
        Err(err) => {
            let missing = err.code() == "docker_unavailable";
            return ok(unavailable_summary(missing));
        }
    };

    let (compose, ps, images, volumes, networks, df) = tokio::join!(
        query(&["compose", "version", "--format", "json"]),
        query(&["ps", "-a", "--format", JSON]),
        query(&["images", "-q"]),
        query(&["volume", "ls", "-q"]),
        query(&["network", "ls", "-q"]),
        query(&["system", "df", "--format", JSON]),
    );

    let containers = parse_containers(&ps.unwrap_or_default());
    let total = containers.len();
    let running = containers.iter().filter(|c| c.state == "running").count();
    let paused = containers.iter().filter(|c| c.state == "paused").count();
    let stopped = total.saturating_sub(running + paused);
    let image_total = images.map(|s| unique_lines(&s)).unwrap_or(0);
    let volume_total = volumes.map(|s| count_lines(&s)).unwrap_or(0);
    let network_total = networks.map(|s| count_lines(&s)).unwrap_or(0);
    let disk_usage = df.map(|s| parse_disk_usage(&s)).unwrap_or_default();
    let compose_version = compose.ok().and_then(|s| parse_compose_version(&s));

    ok(json!({
        "available": true,
        "message": t!("docker.summary_ok").to_string(),
        "server_version": version.server_version,
        "api_version": version.api_version,
        "compose_version": compose_version,
        "os": version.os,
        "arch": version.arch,
        "containers": {
            "total": total,
            "running": running,
            "paused": paused,
            "stopped": stopped,
        },
        "images": {"total": image_total},
        "volumes": {"total": volume_total},
        "networks": {"total": network_total},
        "disk_usage": disk_usage,
    }))
}
