//! 应用部署参数 schema、校验与规范化（只允许配方声明的参数键，值始终经过白名单校验）。

use serde_json::{Map, Value};

use crate::apps::{
    docker::{self, DockerRecipe},
    model::{AppAction, ParameterKind, ParameterSpec},
};

pub const PORT_MIN: u16 = 1024;
pub const PORT_MAX: u16 = 65535;
pub const DEFAULT_DATA_DIR: &str = "./data";

const TIMEZONES: &[&str] = &[
    "UTC",
    "Asia/Shanghai",
    "Asia/Tokyo",
    "Europe/London",
    "America/New_York",
];

/// 用户绝对不能通过参数覆盖的保留键：镜像、命令、挂载与运行特权始终由配方固定。
const FORBIDDEN_KEYS: &[&str] = &[
    "image",
    "command",
    "entrypoint",
    "env",
    "environment",
    "volume",
    "volumes",
    "ports",
    "privileged",
    "user",
    "network_mode",
    "host_path",
    "package",
    "service",
    "docker_host",
    "compose",
    "restart",
    "cap_add",
    "devices",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterError {
    pub code: &'static str,
    pub message: String,
}

impl ParameterError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_parameters",
            message: message.into(),
        }
    }

    fn dangerous(message: impl Into<String>) -> Self {
        Self {
            code: "dangerous_parameter",
            message: message.into(),
        }
    }
}

/// 已通过 schema 校验的 Docker 部署参数（apply 时直接消费）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerParams {
    pub version: String,
    pub port: Option<String>,
    pub smtp_port: Option<String>,
    pub domain: Option<String>,
    pub admin_user: Option<String>,
    pub admin_password: Option<String>,
    pub data_dir: Option<String>,
    pub timezone: Option<String>,
}

impl DockerParams {
    /// 供计划响应、实例配置与审计使用的 JSON；密码键保留原值，由调用方决定是否脱敏。
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        if !self.version.is_empty() {
            map.insert("version".to_string(), Value::String(self.version.clone()));
        }
        for (key, value) in [
            ("port", &self.port),
            ("smtp_port", &self.smtp_port),
            ("domain", &self.domain),
            ("admin_user", &self.admin_user),
            ("admin_password", &self.admin_password),
            ("data_dir", &self.data_dir),
            ("timezone", &self.timezone),
        ] {
            if let Some(value) = value
                && !value.is_empty()
            {
                map.insert(key.to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(map)
    }

    /// 不包含任何密码的公开视图（写入实例 config_json）。
    pub fn public_value(&self) -> Value {
        let mut value = self.to_value();
        if let Value::Object(map) = &mut value {
            map.remove("admin_password");
        }
        value
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedParameters {
    /// 规范化后的计划参数（补齐默认值，保留密码供已确认计划执行）。
    pub value: Value,
    pub params: DockerParams,
    /// 非危险但非法的值：计划仍会生成，但 executable=false。
    pub conflicts: Vec<String>,
}

pub fn apt_schema() -> Vec<ParameterSpec> {
    Vec::new()
}

pub fn docker_schema(recipe: &DockerRecipe) -> Vec<ParameterSpec> {
    let mut schema = vec![ParameterSpec {
        key: "version".to_string(),
        default: recipe
            .versions
            .first()
            .copied()
            .unwrap_or_default()
            .to_string(),
        label: "镜像版本".to_string(),
        description: "选择受控镜像标签，部署后可在版本页升级".to_string(),
        required: true,
        kind: ParameterKind::Select {
            options: recipe
                .versions
                .iter()
                .map(|tag| (*tag).to_string())
                .collect(),
        },
    }];
    for (index, (host, _)) in recipe.ports.iter().enumerate() {
        let Some(key) = recipe.port_key(index) else {
            continue;
        };
        let label = match (recipe.id, key) {
            ("mailpit", "port") => "Web 访问端口",
            (_, "smtp_port") => "SMTP 收件端口",
            _ => "访问端口",
        };
        schema.push(ParameterSpec {
            key: key.to_string(),
            default: (*host).to_string(),
            label: label.to_string(),
            description: "仅监听本机 127.0.0.1，范围 1024-65535".to_string(),
            required: true,
            kind: ParameterKind::Port {
                min: PORT_MIN,
                max: PORT_MAX,
            },
        });
    }
    if supports_domain(recipe) {
        schema.push(ParameterSpec {
            key: "domain".to_string(),
            default: String::new(),
            label: "访问域名".to_string(),
            description: "可选，用于实例标签与站点域名配置".to_string(),
            required: false,
            kind: ParameterKind::Text,
        });
    }
    if let Some((_, _, default_user)) = admin_binding(recipe.id) {
        schema.push(ParameterSpec {
            key: "admin_user".to_string(),
            default: default_user.to_string(),
            label: "管理员账号".to_string(),
            description: "仅允许字母、数字、点、下划线与连字符".to_string(),
            required: true,
            kind: ParameterKind::Text,
        });
        schema.push(ParameterSpec {
            key: "admin_password".to_string(),
            default: String::new(),
            label: "管理员密码".to_string(),
            description: "留空自动生成随机密码；8-128 位，仅允许安全字符".to_string(),
            required: false,
            kind: ParameterKind::Password,
        });
    }
    if has_data_dir(recipe) {
        schema.push(ParameterSpec {
            key: "data_dir".to_string(),
            default: DEFAULT_DATA_DIR.to_string(),
            label: "数据目录".to_string(),
            description: "实例目录下的相对路径，默认 ./data，禁止 .. 与绝对路径".to_string(),
            required: true,
            kind: ParameterKind::Text,
        });
    }
    schema.push(ParameterSpec {
        key: "timezone".to_string(),
        default: "UTC".to_string(),
        label: "时区".to_string(),
        description: "写入容器 TZ 环境变量".to_string(),
        required: false,
        kind: ParameterKind::Select {
            options: TIMEZONES.iter().map(|tz| (*tz).to_string()).collect(),
        },
    });
    schema
}

fn supports_domain(recipe: &DockerRecipe) -> bool {
    !matches!(recipe.category, "database")
        && !matches!(
            recipe.id,
            "redis" | "valkey" | "mongodb" | "mariadb" | "mysql" | "postgresql"
        )
}

fn has_data_dir(recipe: &DockerRecipe) -> bool {
    recipe
        .volumes
        .iter()
        .any(|(host, _)| host.starts_with("./data"))
        || docker::sidecars(recipe).iter().any(|sidecar| {
            sidecar
                .volumes
                .iter()
                .any(|(host, _)| host.starts_with("./data"))
        })
}

/// 管理员账号 / 密码环境变量绑定：(账号键, 密码键, 默认账号)。
pub fn admin_binding(recipe_id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match recipe_id {
        "grafana" => Some((
            "GF_SECURITY_ADMIN_USER",
            "GF_SECURITY_ADMIN_PASSWORD",
            "admin",
        )),
        "mongodb" => Some((
            "MONGO_INITDB_ROOT_USERNAME",
            "MONGO_INITDB_ROOT_PASSWORD",
            "zaook",
        )),
        "mariadb" => Some(("MARIADB_USER", "MARIADB_PASSWORD", "zaook")),
        "mysql" => Some(("MYSQL_USER", "MYSQL_PASSWORD", "zaook")),
        "postgresql" => Some(("POSTGRES_USER", "POSTGRES_PASSWORD", "zaook")),
        "wordpress" => Some(("WORDPRESS_DB_USER", "WORDPRESS_DB_PASSWORD", "wordpress")),
        _ => None,
    }
}

/// 支持域名环境变量的应用。
pub fn domain_env(recipe_id: &str) -> Option<&'static str> {
    match recipe_id {
        "grafana" => Some("GF_SERVER_DOMAIN"),
        "gitea" => Some("GITEA__server__DOMAIN"),
        _ => None,
    }
}

/// 校验并规范化 Docker 部署/更新参数。
///
/// 结构性问题（非对象、未知键、危险键、危险值）返回 `Err`；
/// 普通值错误（端口越界、版本不在列表等）返回 `conflicts`，由调用方让计划保持不可执行。
pub fn validate_docker(
    recipe: &DockerRecipe,
    action: AppAction,
    raw: &Value,
) -> Result<ValidatedParameters, ParameterError> {
    let map = match raw {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return Err(ParameterError::invalid("部署参数必须为 JSON 对象")),
    };
    let schema = docker_schema(recipe);
    let allowed: Vec<&str> = schema.iter().map(|spec| spec.key.as_str()).collect();
    for key in map.keys() {
        if FORBIDDEN_KEYS.contains(&key.as_str()) {
            return Err(ParameterError::dangerous(format!("拒绝危险参数：{key}")));
        }
        if !allowed.contains(&key.as_str()) {
            return Err(ParameterError::invalid(format!("不支持的部署参数：{key}")));
        }
    }
    if !matches!(action, AppAction::Deploy | AppAction::Update) {
        if !map.is_empty() {
            return Err(ParameterError::invalid("该操作不接受部署参数"));
        }
        return Ok(ValidatedParameters {
            value: Value::Null,
            params: DockerParams::default(),
            conflicts: Vec::new(),
        });
    }

    let mut conflicts = Vec::new();
    let mut normalized = Map::new();
    let mut params = DockerParams::default();
    for spec in &schema {
        let present = map.get(&spec.key);
        match &spec.kind {
            ParameterKind::Select { options } => {
                let Some(raw_value) = present else {
                    let default = spec.default.clone();
                    normalized.insert(spec.key.clone(), Value::String(default.clone()));
                    match spec.key.as_str() {
                        "version" => params.version = default,
                        "timezone" => params.timezone = Some(default),
                        _ => {}
                    }
                    continue;
                };
                let matched = raw_value.as_str().map(str::trim).and_then(|candidate| {
                    options.iter().find(|option| option.as_str() == candidate)
                });
                if let Some(option) = matched {
                    normalized.insert(spec.key.clone(), Value::String(option.clone()));
                    match spec.key.as_str() {
                        "version" => params.version = option.clone(),
                        "timezone" => params.timezone = Some(option.clone()),
                        _ => {}
                    }
                } else {
                    if spec.key == "version" {
                        conflicts.push("所选版本不在受控镜像版本列表中".to_string());
                    } else {
                        conflicts.push(format!("参数「{}」必须为可选值之一", label_of(spec)));
                    }
                    normalized.insert(spec.key.clone(), raw_value.clone());
                }
            }
            ParameterKind::Port { min, max } => {
                let target = match spec.key.as_str() {
                    "port" => &mut params.port,
                    "smtp_port" => &mut params.smtp_port,
                    _ => unreachable!("undeclared Docker port parameter"),
                };
                let Some(raw_value) = present else {
                    normalized.insert(spec.key.clone(), Value::String(spec.default.clone()));
                    *target = Some(spec.default.clone());
                    continue;
                };
                let parsed = match raw_value {
                    Value::String(value) => value.trim().parse::<u32>().ok(),
                    Value::Number(number) => {
                        number.as_u64().and_then(|value| u32::try_from(value).ok())
                    }
                    _ => None,
                };
                match parsed {
                    Some(port) if u32::from(*min) <= port && port <= u32::from(*max) => {
                        let port_text = port.to_string();
                        normalized.insert(spec.key.clone(), Value::String(port_text.clone()));
                        *target = Some(port_text);
                    }
                    _ => {
                        conflicts.push(format!(
                            "参数「{}」必须为 {min}-{max} 的整数",
                            label_of(spec)
                        ));
                        normalized.insert(spec.key.clone(), raw_value.clone());
                    }
                }
            }
            ParameterKind::Password => {
                let Some(raw_value) = present else {
                    continue;
                };
                let Some(value) = raw_value.as_str() else {
                    conflicts.push(format!("参数「{}」必须为字符串", label_of(spec)));
                    continue;
                };
                if value.is_empty() {
                    continue;
                }
                if contains_dangerous(value) {
                    return Err(ParameterError::dangerous(format!(
                        "参数「{}」包含不允许的危险字符",
                        label_of(spec)
                    )));
                }
                if !valid_password(value) {
                    conflicts.push(format!(
                        "参数「{}」需为 8-128 位且仅包含安全字符",
                        label_of(spec)
                    ));
                    normalized.insert(spec.key.clone(), raw_value.clone());
                    continue;
                }
                normalized.insert(spec.key.clone(), Value::String(value.to_string()));
                if spec.key == "admin_password" {
                    params.admin_password = Some(value.to_string());
                }
            }
            ParameterKind::Text => {
                let Some(raw_value) = present else {
                    let default = spec.default.clone();
                    normalized.insert(spec.key.clone(), Value::String(default.clone()));
                    apply_text_param(&spec.key, &default, &mut params);
                    continue;
                };
                let Some(raw_text) = raw_value.as_str() else {
                    conflicts.push(format!("参数「{}」必须为字符串", label_of(spec)));
                    continue;
                };
                let value = raw_text.trim();
                if value.is_empty() {
                    if spec.required {
                        conflicts.push(format!("缺少必填参数「{}」", label_of(spec)));
                        normalized.insert(spec.key.clone(), Value::String(String::new()));
                    } else {
                        normalized.insert(spec.key.clone(), Value::String(String::new()));
                    }
                    continue;
                }
                if contains_dangerous(value) {
                    return Err(ParameterError::dangerous(format!(
                        "参数「{}」包含不允许的危险字符",
                        label_of(spec)
                    )));
                }
                if spec.key == "data_dir" && (value.starts_with('/') || value.starts_with('~')) {
                    return Err(ParameterError::dangerous("参数「数据目录」禁止绝对路径"));
                }
                let valid = match spec.key.as_str() {
                    "domain" => valid_domain(value),
                    "admin_user" => valid_admin_user(value),
                    "data_dir" => valid_data_dir(value),
                    _ => valid_generic_text(value),
                };
                if !valid {
                    conflicts.push(format!("参数「{}」格式不合法", label_of(spec)));
                    normalized.insert(spec.key.clone(), raw_value.clone());
                    continue;
                }
                let normalized_value = if spec.key == "domain" {
                    value.to_ascii_lowercase()
                } else {
                    value.to_string()
                };
                normalized.insert(spec.key.clone(), Value::String(normalized_value.clone()));
                apply_text_param(&spec.key, &normalized_value, &mut params);
            }
        }
    }
    // 必须先解析所有端口；两个可配置端口互换时并不冲突。
    if let Some(port) = params.port.as_deref() {
        for index in 1..recipe.ports.len() {
            if recipe.host_port(index, &params) == port {
                let other = if recipe.port_key(index).is_some() {
                    "SMTP 收件端口"
                } else {
                    "配方内其他固定端口"
                };
                conflicts.push(format!("参数「访问端口」与{other}冲突：{port}"));
            }
        }
    }
    Ok(ValidatedParameters {
        value: Value::Object(normalized),
        params,
        conflicts,
    })
}

fn apply_text_param(key: &str, value: &str, params: &mut DockerParams) {
    if value.is_empty() {
        return;
    }
    match key {
        "domain" => params.domain = Some(value.to_string()),
        "admin_user" => params.admin_user = Some(value.to_string()),
        "data_dir" => params.data_dir = Some(value.to_string()),
        _ => {}
    }
}

fn label_of(spec: &ParameterSpec) -> &str {
    if spec.label.is_empty() {
        &spec.key
    } else {
        &spec.label
    }
}

/// apply 阶段重新校验已保存计划的参数，确保被篡改或过期的计划不能绕过 schema。
pub fn validate_docker_stored(
    recipe: &DockerRecipe,
    action: AppAction,
    raw: &Value,
) -> Result<DockerParams, ParameterError> {
    let validated = validate_docker(recipe, action, raw)?;
    if !validated.conflicts.is_empty() {
        return Err(ParameterError {
            code: "invalid_plan_parameters",
            message: validated.conflicts.join("；"),
        });
    }
    if matches!(action, AppAction::Deploy | AppAction::Update)
        && !recipe.versions.contains(&validated.params.version.as_str())
    {
        return Err(ParameterError {
            code: "invalid_plan_parameters",
            message: "所选版本不在受控镜像版本列表中".to_string(),
        });
    }
    Ok(validated.params)
}

pub fn validate_apt_parameters(raw: &Value) -> Result<(), ParameterError> {
    match raw {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(ParameterError::invalid("系统软件操作不支持部署参数")),
    }
}

/// 更新计划继承实例已有的非版本参数，避免升级时丢失自定义端口、域名与数据目录。
pub fn merge_update_parameters(raw: &Value, existing: Option<&Value>) -> Value {
    let mut map = match raw {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        other => return other.clone(),
    };
    if let Some(Value::Object(existing)) = existing {
        for (key, value) in existing {
            if matches!(key.as_str(), "version" | "admin_password")
                || FORBIDDEN_KEYS.contains(&key.as_str())
            {
                continue;
            }
            if !map.contains_key(key) {
                map.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(map)
}

/// 将参数中的密码类字段替换为 `***`（响应与审计展示使用）。
pub fn redact_parameters(value: &mut Value) {
    if let Value::Object(map) = value {
        for (key, item) in map.iter_mut() {
            let lower = key.to_ascii_lowercase();
            if (lower.contains("password") || lower.contains("secret") || lower.contains("token"))
                && item.as_str().is_some_and(|text| !text.is_empty())
            {
                *item = Value::String("***".to_string());
            }
        }
    }
}

pub fn redacted(value: &Value) -> Value {
    let mut out = value.clone();
    redact_parameters(&mut out);
    out
}

fn contains_dangerous(value: &str) -> bool {
    value.chars().any(char::is_control)
        || value.contains("..")
        || value.chars().any(|c| {
            matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '<' | '>' | '\\' | '"' | '\'' | '#'
            )
        })
}

fn valid_generic_text(value: &str) -> bool {
    value.chars().count() <= 128
}

fn valid_domain(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    let host = value.strip_suffix('.').unwrap_or(value);
    if host.is_empty() {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && label
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_admin_user(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_data_dir(value: &str) -> bool {
    if value.len() > 64 || !value.starts_with("./") {
        return false;
    }
    let rest = &value[2..];
    !rest.is_empty()
        && !rest.ends_with('/')
        && rest.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn valid_password(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'~' | b'!' | b'@' | b'%' | b'^' | b'+' | b'=' | b':' | b'-'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::model::ParameterKind;
    use serde_json::json;

    fn new_recipe_ids() -> [&'static str; 10] {
        [
            "wordpress",
            "halo",
            "nginx-proxy-manager",
            "mongodb",
            "valkey",
            "grafana",
            "jenkins",
            "registry",
            "adminer",
            "mailpit",
        ]
    }

    #[test]
    fn schemas_cover_all_new_templates_with_required_kinds() {
        for id in new_recipe_ids() {
            let recipe = docker::find_recipe(id).unwrap();
            let schema = docker_schema(recipe);
            let keys: Vec<&str> = schema.iter().map(|spec| spec.key.as_str()).collect();
            assert!(keys.contains(&"version"), "{id} version");
            assert!(keys.contains(&"port"), "{id} port");
            assert!(keys.contains(&"timezone"), "{id} timezone");
            if has_data_dir(recipe) {
                assert!(keys.contains(&"data_dir"), "{id} data_dir");
            }
            assert!(
                schema.iter().any(|spec| spec.key == "version"
                    && matches!(&spec.kind, ParameterKind::Select { .. })),
                "{id} version select"
            );
            assert!(
                schema
                    .iter()
                    .any(|spec| spec.key == "port"
                        && matches!(&spec.kind, ParameterKind::Port { .. })),
                "{id} port kind"
            );
            assert!(
                schema.iter().any(|spec| spec.key == "timezone"
                    && matches!(&spec.kind, ParameterKind::Select { .. })),
                "{id} timezone select"
            );
        }
        let wp = docker::find_recipe("wordpress").unwrap();
        let schema = docker_schema(wp);
        assert!(
            schema
                .iter()
                .any(|spec| spec.key == "admin_password" && spec.kind == ParameterKind::Password)
        );
        assert!(schema.iter().any(|spec| spec.key == "domain"));
    }

    #[test]
    fn mailpit_ports_round_trip_through_plans_and_updates() {
        let recipe = docker::find_recipe("mailpit").unwrap();
        for (raw, web, smtp) in [
            (Value::Null, "8025", "1025"),
            (json!({"port": 1025, "smtp_port": "08025"}), "1025", "8025"),
            (json!({"smtp_port": 65535}), "8025", "65535"),
            (json!({"port": 1024}), "1024", "1025"),
        ] {
            let plan = validate_docker(recipe, AppAction::Deploy, &raw).unwrap();
            assert!(plan.conflicts.is_empty(), "{raw}");
            let params = validate_docker_stored(recipe, AppAction::Deploy, &plan.value).unwrap();
            let config = params.public_value();
            assert_eq!(config["port"], web);
            assert_eq!(config["smtp_port"], smtp);
            let merged = merge_update_parameters(&Value::Null, Some(&config));
            let updated = validate_docker_stored(recipe, AppAction::Update, &merged).unwrap();
            let yaml = docker::compose_yaml_with_params(
                recipe,
                "docker.mailpit",
                &docker::instance_id(recipe),
                &updated.version,
                &updated,
            );
            assert!(yaml.contains(&format!("127.0.0.1:{web}:8025")));
            assert!(yaml.contains(&format!("127.0.0.1:{smtp}:1025")));
        }
    }

    #[test]
    fn smtp_override_is_mailpit_only_and_cannot_collide_or_escape_loopback() {
        let mailpit = docker::find_recipe("mailpit").unwrap();
        for raw in [
            json!({"port": 1025}),
            json!({"smtp_port": "8025"}),
            json!({"port": "09000", "smtp_port": 9000}),
            json!({"smtp_port": 1023}),
            json!({"smtp_port": 65536}),
            json!({"smtp_port": "0.0.0.0:2525"}),
        ] {
            let plan = validate_docker(mailpit, AppAction::Deploy, &raw).unwrap();
            assert!(!plan.conflicts.is_empty(), "{raw}");
            assert!(validate_docker_stored(mailpit, AppAction::Deploy, &plan.value).is_err());
        }
        for id in ["adminer", "caddy", "nginx-proxy-manager"] {
            let recipe = docker::find_recipe(id).unwrap();
            assert!(
                validate_docker(recipe, AppAction::Deploy, &json!({"smtp_port": 2525})).is_err()
            );
        }
        let caddy = docker::find_recipe("caddy").unwrap();
        assert!(validate_docker_stored(caddy, AppAction::Deploy, &json!({"port": 8443})).is_err());
        let adminer = docker::find_recipe("adminer").unwrap();
        let params =
            validate_docker_stored(adminer, AppAction::Deploy, &json!({"port": 18083})).unwrap();
        let yaml = docker::compose_yaml_with_params(
            adminer,
            "docker.adminer",
            &docker::instance_id(adminer),
            &params.version,
            &params,
        );
        assert!(yaml.contains("127.0.0.1:18083:8080"));
    }

    #[test]
    fn validates_and_normalizes_valid_parameters() {
        let recipe = docker::find_recipe("wordpress").unwrap();
        let raw = json!({
            "version": " 6.8-php8.3-apache ",
            "port": "8099",
            "domain": " Blog.Example.com ",
            "admin_user": "wp_admin",
            "admin_password": "Str0ng-pass!",
            "data_dir": "./data/site",
            "timezone": "Asia/Shanghai"
        });
        let validated = validate_docker(recipe, AppAction::Deploy, &raw).unwrap();
        assert!(validated.conflicts.is_empty());
        assert_eq!(validated.value["version"], "6.8-php8.3-apache");
        assert_eq!(validated.value["port"], "8099");
        assert_eq!(validated.value["domain"], "blog.example.com");
        assert_eq!(validated.params.admin_user.as_deref(), Some("wp_admin"));
        assert_eq!(
            validated.params.admin_password.as_deref(),
            Some("Str0ng-pass!")
        );
        assert_eq!(validated.params.data_dir.as_deref(), Some("./data/site"));
        assert_eq!(validated.params.timezone.as_deref(), Some("Asia/Shanghai"));
    }

    #[test]
    fn defaults_are_filled_and_secret_is_omitted_when_empty() {
        let recipe = docker::find_recipe("grafana").unwrap();
        let validated = validate_docker(recipe, AppAction::Deploy, &Value::Null).unwrap();
        assert!(validated.conflicts.is_empty());
        assert_eq!(validated.params.version, "12.3.0");
        assert_eq!(validated.params.port.as_deref(), Some("3002"));
        assert_eq!(validated.params.admin_user.as_deref(), Some("admin"));
        assert!(validated.params.admin_password.is_none());
        assert_eq!(validated.params.data_dir, None);
        assert_eq!(validated.value.get("admin_password"), None);
        assert_eq!(validated.params.timezone.as_deref(), Some("UTC"));
    }

    #[test]
    fn rejects_dangerous_keys_and_values() {
        let recipe = docker::find_recipe("wordpress").unwrap();
        for key in ["image", "command", "volumes", "privileged", "env"] {
            let mut params = Map::new();
            params.insert(key.to_string(), json!("evil"));
            let err =
                validate_docker(recipe, AppAction::Deploy, &Value::Object(params)).unwrap_err();
            assert_eq!(err.code, "dangerous_parameter", "{key}");
        }
        let err = validate_docker(recipe, AppAction::Deploy, &json!({"unknown": "x"})).unwrap_err();
        assert_eq!(err.code, "invalid_parameters");

        for raw in [
            json!({"domain": "evil.com; rm -rf /"}),
            json!({"domain": "../etc/passwd"}),
            json!({"data_dir": "./data/../etc"}),
            json!({"data_dir": "/etc/zaook"}),
            json!({"admin_user": "root$(id)"}),
            json!({"admin_password": "abc$defgh"}),
        ] {
            let err = validate_docker(recipe, AppAction::Deploy, &raw).unwrap_err();
            assert_eq!(err.code, "dangerous_parameter", "{raw}");
        }
    }

    #[test]
    fn invalid_values_become_non_executable_conflicts() {
        let recipe = docker::find_recipe("wordpress").unwrap();
        for raw in [
            json!({"version": "evil"}),
            json!({"version": null}),
            json!({"port": "22"}),
            json!({"port": "abc"}),
            json!({"domain": "bad_domain"}),
            json!({"admin_user": "-bad"}),
            json!({"admin_password": "short"}),
            json!({"data_dir": "relative"}),
            json!({"timezone": "Mars/Olympus"}),
        ] {
            let validated = validate_docker(recipe, AppAction::Deploy, &raw).unwrap();
            assert!(!validated.conflicts.is_empty(), "{raw}");
            assert_eq!(
                validate_docker_stored(recipe, AppAction::Deploy, &validated.value)
                    .unwrap_err()
                    .code,
                "invalid_plan_parameters",
                "{raw}"
            );
        }
    }

    #[test]
    fn non_versioned_actions_require_empty_parameters() {
        let recipe = docker::find_recipe("wordpress").unwrap();
        assert!(validate_docker(recipe, AppAction::Remove, &Value::Null).is_ok());
        assert!(validate_docker(recipe, AppAction::Remove, &json!({})).is_ok());
        let err = validate_docker(
            recipe,
            AppAction::Remove,
            &json!({"version": "6.9-php8.3-apache"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_parameters");
    }

    #[test]
    fn update_merge_preserves_existing_configuration_but_not_secrets_or_version() {
        let existing = json!({
            "version": "6.8-php8.3-apache",
            "port": "8099",
            "domain": "blog.example.com",
            "admin_user": "wp_admin",
            "admin_password": "must-not-copy",
            "data_dir": "./data/site",
            "timezone": "Asia/Shanghai"
        });
        let merged =
            merge_update_parameters(&json!({"version": "6.9-php8.3-apache"}), Some(&existing));
        assert_eq!(merged["version"], "6.9-php8.3-apache");
        assert_eq!(merged["port"], "8099");
        assert_eq!(merged["domain"], "blog.example.com");
        assert_eq!(merged["admin_user"], "wp_admin");
        assert_eq!(merged["data_dir"], "./data/site");
        assert_eq!(merged["timezone"], "Asia/Shanghai");
        assert!(merged.get("admin_password").is_none());
    }

    #[test]
    fn redaction_hides_password_and_keeps_other_fields() {
        let mut value = json!({
            "version": "6.9-php8.3-apache",
            "admin_user": "wordpress",
            "admin_password": "Str0ng-pass!"
        });
        redact_parameters(&mut value);
        assert_eq!(value["admin_password"], "***");
        assert_eq!(value["admin_user"], "wordpress");
        assert_eq!(
            redacted(&json!({"admin_password": ""}))["admin_password"],
            ""
        );
    }

    #[test]
    fn apt_parameters_only_allow_empty_values() {
        assert!(validate_apt_parameters(&Value::Null).is_ok());
        assert!(validate_apt_parameters(&json!({})).is_ok());
        for raw in [json!({"version": "1"}), json!(["x"]), json!("x")] {
            assert_eq!(
                validate_apt_parameters(&raw).unwrap_err().code,
                "invalid_parameters"
            );
        }
    }
}
