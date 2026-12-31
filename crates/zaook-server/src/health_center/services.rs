use std::{borrow::Cow, collections::HashMap};

use serde::Deserialize;
use tokio::process::Command;

use crate::ops;

use super::{Finding, runtime::output, service_counts, unknown};

pub(super) async fn inspect(id: &str, scope: Option<&[String]>) -> Finding {
    if id == "services.list" {
        return match ops::list_services().await {
            Ok(list) if list.available => service_counts(&list.items, scope),
            _ => unknown("当前无法读取 systemd 服务状态，请检查面板权限与运行环境。"),
        };
    }
    if scope.is_some_and(|ids| !ids.iter().any(|s| valid_service(s))) {
        return unknown("当前授权范围内没有可检查的服务单元。");
    }
    let scoped_units = scope.into_iter().flatten().filter(|s| valid_service(s));
    if id == "services.dependencies.read" {
        let mut cmd = Command::new("systemctl");
        cmd.args([
            "show",
            "--all",
            "--no-pager",
            "--property=Id,LoadState,ActiveState,Requires,BindsTo",
            "--",
        ]);
        if scope.is_some() {
            cmd.args(scoped_units);
        } else {
            cmd.arg("*.service");
        }
        output(&mut cmd, 1024 * 1024)
            .await
            .as_deref()
            .and_then(|s| dependencies(s, scope))
            .unwrap_or_else(|| unknown("未能获取完整的 systemd 服务依赖快照，请检查单元与权限。"))
    } else {
        // Ask for trusted unit metadata and severity only, never MESSAGE,
        // _CMDLINE, or text search in a service's user-controlled messages.
        let mut cmd = Command::new("journalctl");
        cmd.args([
            "--system",
            "--no-pager",
            "--quiet",
            "--since=-15min",
            "--lines=200",
            "--output=json",
            "--output-fields=_SYSTEMD_UNIT,PRIORITY",
        ]);
        if scope.is_some() {
            cmd.args(scoped_units.map(|unit| format!("_SYSTEMD_UNIT={unit}")));
        } else {
            cmd.arg("--unit=*.service");
        }
        output(&mut cmd, 256 * 1024)
            .await
            .as_deref()
            .and_then(|s| log_counts(s, scope))
            .unwrap_or_else(|| {
                unknown("近 15 分钟没有可核实的服务日志样本，请检查 journal 和读取权限。")
            })
    }
}

fn valid_service(name: &str) -> bool {
    name.ends_with(".service") && ops::valid_unit_name(name)
}

fn visible(name: &str, scope: Option<&[String]>) -> bool {
    valid_service(name) && scope.is_none_or(|ids| ids.iter().any(|id| id == name))
}

fn dependencies(text: &str, scope: Option<&[String]>) -> Option<Finding> {
    let mut units = HashMap::new();
    for block in text.trim().split("\n\n") {
        let field = |key: &str| block.lines().find_map(|line| line.strip_prefix(key));
        let name = field("Id=")?;
        if !visible(name, scope) {
            continue;
        }
        let failed = field("ActiveState=")? == "failed"
            || matches!(
                field("LoadState=")?,
                "error" | "not-found" | "bad-setting" | "masked"
            );
        let edges = [field("Requires=")?, field("BindsTo=")?];
        units.insert(name, (failed, edges));
    }
    // Only count relationships whose two endpoints are both visible. A
    // stopped oneshot dependency alone is not a failed dependency.
    let mut checked = 0;
    let mut affected = 0;
    for (_, edges) in units.values() {
        let mut targets = edges
            .iter()
            .flat_map(|list| list.split_ascii_whitespace())
            .filter_map(|name| units.get(name))
            .peekable();
        if targets.peek().is_some() {
            checked += 1;
            affected += usize::from(targets.any(|(failed, _)| *failed));
        }
    }
    if checked == 0 {
        return Some(unknown(
            "可见服务间没有可核对的 Requires 或 BindsTo 强依赖。",
        ));
    }
    let detail = format!(
        "可见范围内 {checked} 个服务具有强依赖，其中 {affected} 个依赖了失败、屏蔽或加载异常的服务。仅核对已取得状态的服务单元。"
    );
    Some((if affected > 0 { "warning" } else { "ok" }, detail))
}

#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(rename = "_SYSTEMD_UNIT", borrow, default)]
    unit: Cow<'a, str>,
    #[serde(rename = "PRIORITY", borrow)]
    priority: Option<&'a str>,
}

fn log_counts(text: &str, scope: Option<&[String]>) -> Option<Finding> {
    let mut total = 0;
    let mut errors = 0;
    for line in text.lines() {
        let row: Entry<'_> = serde_json::from_str(line).ok()?;
        if !visible(&row.unit, scope) {
            continue;
        }
        match row.priority? {
            "0" | "1" | "2" | "3" => errors += 1,
            "4" | "5" | "6" | "7" => (),
            _ => return None,
        }
        total += 1;
    }
    if total == 0 {
        return None;
    }
    let detail = format!(
        "近 15 分钟的 journal 抽样（最新至多 200 条）：可见服务记录 {total} 条，错误及以上级别 {errors} 条。不是全量统计。"
    );
    Some((if errors > 0 { "warning" } else { "ok" }, detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_warning_requires_two_visible_endpoints() {
        let unit = |id: &str, state: &str, requires: &str| {
            format!(
                "Id={id}.service\nActiveState={state}\nLoadState=loaded\nRequires={requires}\nBindsTo="
            )
        };
        let text = [
            unit("a", "active", "b.service hidden.service"),
            unit("b", "inactive", ""),
            unit("hidden", "failed", ""),
        ]
        .join("\n\n");
        let check = |ids: &[String]| dependencies(&text, Some(ids)).unwrap();
        assert_eq!(check(&["a.service".into()]).0, "unknown");
        assert_eq!(check(&["a.service".into(), "b.service".into()]).0, "ok");
        let all = dependencies(&text, None).unwrap();
        assert_eq!(all.0, "warning");
        assert!(!all.1.contains("hidden"));
        assert!(!valid_service("--all.service"));
        assert!(!valid_service("*.service"));
    }

    #[test]
    fn journal_severity_and_scope_not_message_content_control_counts() {
        let rows = r#"{"_SYSTEMD_UNIT":"a.service","PRIORITY":"6","MESSAGE":"error private"}
{"_SYSTEMD_UNIT":"b.service","PRIORITY":"3"}"#;
        let one = log_counts(rows, Some(&["a.service".into()])).unwrap();
        assert_eq!(one.0, "ok");
        assert!(!one.1.contains("private"));
        assert!(log_counts(rows, Some(&[])).is_none());
        assert_eq!(log_counts(rows, None).unwrap().0, "warning");
        assert!(log_counts("", None).is_none());
        assert!(log_counts(r#"{"_SYSTEMD_UNIT":"a.service","PRIORITY":"bad"}"#, None).is_none());
    }
}
