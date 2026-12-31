//! Muse Code subscription observations, not muse.ai web allowances. The CLI does
//! not identify the account, so the operator must map one export to one owner/id.
use super::*;
use crate::hub_common::now_unix;
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

const MAX_BYTES: u64 = 128 * 1024;
const DAY_MS: i64 = 86_400_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Export {
    schema_version: u32,
    allowance: Option<Allowance>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Period {
    pub used_percent: f64,
    pub resets_at_ms: i64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Allowance {
    pub as_of_ms: i64,
    pub window: Period,
    pub weekly: Period,
}

impl Allowance {
    fn validate(&self, now: i64) -> Result<(), AppError> {
        let seen = self.as_of_ms;
        if seen < now - 7 * DAY_MS || seen > now + 60_000 {
            return Err(AppError::Validation(
                "用量采集时间过旧或在未来，请重新导出".into(),
            ));
        }
        for p in [self.window, self.weekly] {
            if !(0.0..=100.0).contains(&p.used_percent)
                || p.resets_at_ms <= seen
                || p.resets_at_ms > seen + 8 * DAY_MS
            {
                return Err(AppError::Validation("用量百分比或重置时间无效".into()));
            }
        }
        if self.weekly.resets_at_ms.max(self.window.resets_at_ms) <= now {
            return Err(AppError::Validation(
                "两个额度窗口均已过期，请重新导出".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn current(self, now: i64) -> impl Iterator<Item = (&'static str, Period)> {
        [("muse_window", self.window), ("muse_weekly", self.weekly)]
            .into_iter()
            .filter(move |(_, p)| p.resets_at_ms > now * 1000)
    }
}

fn parse(bytes: &[u8]) -> Result<Allowance, AppError> {
    let export = serde_json::from_slice::<Export>(bytes)
        .map_err(|_| AppError::Validation("Muse Code 用量格式无效".into()))?;
    if export.schema_version != 1 {
        return Err(AppError::Validation("仅支持 Muse Code 用量格式 v1".into()));
    }
    export
        .allowance
        .ok_or_else(|| AppError::Validation("本次没有可用的订阅额度，未修改上次记录".into()))
}

pub(super) async fn record(
    db: &Db,
    owner: i64,
    id: i64,
    revision: i64,
    allowance: Allowance,
    source: &'static str,
) -> Result<bool, AppError> {
    allowance.validate(now_unix() * 1000)?;
    let encoded = crate::hub_common::encode(&allowance)?;
    db.with_conn(move |conn| {
        let tx=conn.unchecked_transaction()?;
        operations::guard(&tx,owner,id,Some(revision))?;
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM connections WHERE id=?1 AND user_id=?2 AND enabled=1 AND kind='muse')",[id,owner],|r|r.get(0))?;
        if !valid {return Err(unavailable());}
        let changed = tx.execute("INSERT INTO muse_allowances(connection_id,observed_ms,allowance_json,source)
            VALUES(?1,?2,?3,?4) ON CONFLICT(connection_id) DO UPDATE SET observed_ms=excluded.observed_ms,
            allowance_json=excluded.allowance_json, source=excluded.source WHERE excluded.observed_ms>muse_allowances.observed_ms",
            params![id,allowance.as_of_ms,encoded,source])?;
        if changed==0 { return Ok(false); }
        let detail=format!("Muse Code · 5 小时已用 {}% · 本周已用 {}%",allowance.window.used_percent,allowance.weekly.used_percent);
        monitoring::observe(&tx,owner,id,Some(&detail))?;
        tx.commit()?;
        Ok(true)
    }).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    revision: i64,
    allowance: Allowance,
}

pub(super) async fn import(
    access: Access,
    Path(id): Path<i64>,
    body: Result<Json<Import>, JsonRejection>,
) -> Reply {
    let input = json_body(body)?;
    let result = record(
        &access.state.db,
        access.user_id,
        id,
        input.revision,
        input.allowance,
        "import",
    )
    .await;
    audit_result(
        &access,
        "connections.muse.import",
        &id.to_string(),
        matches!(result, Ok(true)),
        json!({}),
    )
    .await;
    if !result? {
        return Err(AppError::api(
            StatusCode::CONFLICT,
            "stale_observation",
            "已有相同或更新的用量记录",
        ));
    }
    monitoring::notify(&access, id).await;
    Ok(Json(ApiResponse {
        data: json!({"id":id}),
    }))
}

fn read_export(path: PathBuf) -> Result<Option<Allowance>, AppError> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_BYTES || meta.mode() & 0o022 != 0 {
        return Err(AppError::Validation(
            "Muse 用量源须为不超过 128 KiB、组及其他用户不可写的独立普通文件".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(AppError::Validation("Muse 用量源过大".into()));
    }
    parse(&bytes).map(Some)
}

// Only operator-configured data files, never a command, cookie, or account path from the UI.
pub(super) async fn sync(state: &AppState, dir: PathBuf) -> Result<(), AppError> {
    let accounts = state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT user_id,id,revision FROM connections WHERE enabled=1 AND kind='muse'",
            )?;
            Ok(stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    for (owner, id, revision) in accounts {
        let path = dir.join(format!("{owner}-{id}.json"));
        let allowance = match tokio::task::spawn_blocking(move || read_export(path)).await {
            Ok(Ok(Some(value))) => value,
            Ok(Ok(None)) => continue,
            _ => {
                tracing::warn!(id, "无法读取 Muse Code 用量源");
                continue;
            }
        };
        let Ok(access) = crate::hub::user_access(state, owner).await else {
            continue;
        };
        if !access.allows("connections.manage") || !access.allows("connections.read") {
            continue;
        }
        match record(&state.db, owner, id, revision, allowance, "file").await {
            Ok(true) => monitoring::notify(&access, id).await,
            Ok(false) => {}
            Err(e) => tracing::warn!(id, code = e.code(), "未采用 Muse Code 用量快照"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_is_projected_and_missing_allowance_is_not_zero() {
        let raw=br#"{"schemaVersion":1,"allowance":{"tier":"private-field","window":{"usedPercent":1.5,"resetsAtMs":1794651434000},"weekly":{"usedPercent":7,"resetsAtMs":1794787200000},"asOfMs":1794636810548,"source":"mint"}}"#;
        let value = parse(raw).unwrap();
        value.validate(1794636810548).unwrap();
        assert_eq!(
            value.current(1794651434).collect::<Vec<_>>()[0].0,
            "muse_weekly"
        );
        assert!(!json!(value).to_string().contains("private-field"));
        assert!(value.validate(1794787200000).is_err());
        assert!(parse(br#"{"schemaVersion":1,"allowance":null}"#).is_err());
        let mut data = json!(value);
        data["weekly"]["usedPercent"] = json!(100.1);
        assert!(
            serde_json::from_value::<Allowance>(data)
                .unwrap()
                .validate(1794636810548)
                .is_err()
        );
    }
}
