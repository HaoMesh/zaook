//! Offline, lossy projection of one tools/list page. Never retain JSON schemas,
//! annotations, client configuration, cursors or remote resource references.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{error::AppError, hub_common::bad};

#[derive(Serialize, Deserialize)]
pub(super) struct Catalog {
    tools: Vec<Tool>,
    partial: bool,
}

#[derive(Serialize, Deserialize)]
struct Tool {
    name: String,
    description: String,
    parameters: Vec<String>,
}

fn invalid() -> AppError {
    bad(
        "invalid_tools_list",
        "请导入有效的 MCP tools/list 结果（最多 256 KiB、100 项，名称不可重复，inputSchema 须为 object）",
    )
}

fn identifier(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

pub(super) fn import(raw: &str) -> Result<Catalog, AppError> {
    if raw.len() > 256 * 1024 {
        return Err(invalid());
    }
    let doc: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    let body = if let Some(result) = doc.get("result") {
        if doc["jsonrpc"] != "2.0"
            || !(doc["id"].is_string() || doc["id"].is_i64())
            || doc.get("tools").is_some()
        {
            return Err(invalid());
        }
        result
    } else {
        if doc.get("jsonrpc").is_some() {
            return Err(invalid());
        }
        &doc
    };
    for object in [&doc, body] {
        if ["method", "error", "command", "args", "env", "mcpServers"]
            .iter()
            .any(|key| object.get(*key).is_some())
        {
            return Err(invalid());
        }
    }
    let partial = match body.get("nextCursor") {
        None => false,
        Some(Value::String(s)) if !s.is_empty() => true,
        _ => return Err(invalid()),
    };
    let items = body["tools"]
        .as_array()
        .filter(|v| v.len() <= 100)
        .ok_or_else(invalid)?;
    let mut names = HashSet::with_capacity(items.len());
    let mut tools = Vec::with_capacity(items.len());
    for item in items {
        let name = item["name"]
            .as_str()
            .filter(|s| identifier(s))
            .ok_or_else(invalid)?;
        if !names.insert(name) {
            return Err(invalid());
        }
        let description = match item.get("description") {
            None => "",
            Some(Value::String(s))
                if s.chars().count() <= 2000 && !s.contains(super::unsafe_char) =>
            {
                s.trim()
            }
            _ => return Err(invalid()),
        };
        let schema = &item["inputSchema"];
        if schema["type"] != "object" {
            return Err(invalid());
        }
        let mut parameters = Vec::new();
        if let Some(properties) = schema.get("properties") {
            let fields = properties
                .as_object()
                .filter(|p| p.len() <= 64)
                .ok_or_else(invalid)?;
            for (key, spec) in fields {
                if !identifier(key) || !(spec.is_object() || spec.is_boolean()) {
                    return Err(invalid());
                }
                parameters.push(key.clone());
            }
        }
        if let Some(required) = schema.get("required") {
            let required = required
                .as_array()
                .filter(|p| p.len() <= parameters.len())
                .ok_or_else(invalid)?;
            let mut seen = HashSet::new();
            for key in required {
                let key = key.as_str().ok_or_else(invalid)?;
                if !seen.insert(key) || !parameters.iter().any(|s| s == key) {
                    return Err(invalid());
                }
            }
        }
        tools.push(Tool {
            name: name.into(),
            description: description.into(),
            parameters,
        });
    }
    Ok(Catalog { tools, partial })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn imports_metadata_only_and_never_follows_cursors_or_refs() {
        let result = json!({"tools":[{"name":"echo", "description":"一行说明", "inputSchema":{"type":"object", "properties":{"arg":{"$ref":"file:///anything", "default":"private"}},"required":["arg"]}}],"nextCursor":"secret"});
        let rpc = json!({"jsonrpc":"2.0","id":1,"result":result});
        for raw in [result, rpc] {
            assert_eq!(
                json!(import(&raw.to_string()).unwrap()),
                json!({"partial":true,"tools":[{"name":"echo","description":"一行说明","parameters":["arg"]}]})
            );
        }
    }

    #[test]
    fn refuses_calls_duplicate_names_and_invalid_schemas() {
        let tool = json!({"name":"echo","inputSchema":{"type":"object"}});
        for invalid in [
            json!({"method":"tools/call", "tools":[]}),
            json!({"tools":[tool,tool]}),
            json!({"tools":[{"name":"foo","inputSchema":{"type":"array"}}]}),
            json!({"tools":[{"name":"a","inputSchema":{"type":"object","required":["missing"]}}]}),
            json!({"tools":[{"name":"a\n","inputSchema":{"type":"object"}}]}),
            json!({"tools":[],"command":"local"}),
            json!({"jsonrpc":"2.0","id":1,"result":{"tools":[]},"error":{}}),
        ] {
            assert!(import(&invalid.to_string()).is_err());
        }
    }
}
