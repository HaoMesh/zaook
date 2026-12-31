//! Personal channels. Saving or listing a channel never contacts a provider.
mod mcp;
mod provider;

use axum::{
    Json, Router,
    extract::{Path, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api::{ApiResponse, AppState, json_body},
    auth::random_hex,
    db::Db,
    error::AppError,
    hub::Access,
    hub_common::{bad, encode, not_found, now_unix, sha256_hex},
};

type Reply = Result<Json<ApiResponse<Value>>, AppError>;
type Payload<T> = Result<Json<T>, JsonRejection>;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/connections/channels", get(list).post(create))
        .route("/connections/channels/{id}", put(update).delete(remove))
        .route("/connections/channels/{id}/github", get(github))
        .route(
            "/connections/channels/{id}/github-tools",
            post(github_tools),
        )
        .route("/connections/channels/{id}/tools", get(tools))
        .route("/connections/channels/{id}/preview", post(preview))
        .route("/connections/channels/{id}/send", post(send))
}

fn unavailable() -> AppError {
    not_found("channel_unavailable", "连接不存在或类型不匹配")
}

fn unsafe_char(c: char) -> bool {
    (c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    kind: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    tools_json: String,
}

// Encrypt the entire provider-specific configuration, including destinations and
// the reduced MCP catalog. This type is never a response DTO.
#[derive(Deserialize, Serialize)]
enum Config {
    Telegram { token: String, target: String },
    Slack { token: String, target: String },
    Feishu { token: String },
    Github { token: String },
    Mcp(mcp::Catalog),
}

impl Input {
    fn parse(self) -> Result<(String, String, Config), AppError> {
        let Self {
            name,
            kind,
            token,
            target,
            tools_json,
        } = self;
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > 64
            || name.contains(char::is_control)
            || name.contains(unsafe_char)
            || name.contains("://")
            || (!token.is_empty() && name.contains(token.as_str()))
        {
            return Err(bad(
                "invalid_channel_name",
                "请填写 1 到 64 字的单行别名，勿含网址或凭据",
            ));
        }
        if kind != "mcp" && !tools_json.is_empty()
            || kind == "mcp" && !token.is_empty()
            || !matches!(kind.as_str(), "telegram" | "slack") && !target.is_empty()
        {
            return Err(bad("invalid_channel_input", "配置与连接类型不匹配"));
        }
        let config = match kind.as_str() {
            "telegram" => Config::Telegram { token, target },
            "slack" => Config::Slack { token, target },
            "feishu" => Config::Feishu { token },
            "github" => Config::Github { token },
            "mcp" => Config::Mcp(mcp::import(&tools_json)?),
            _ => return Err(bad("invalid_channel_kind", "不支持此连接类型")),
        };
        config.validate()?;
        Ok((name.to_owned(), kind, config))
    }
}

async fn save(db: &Db, owner: i64, id: Option<i64>, input: Input) -> Result<i64, AppError> {
    let (name, kind, config) = input.parse()?;
    let store = db.clone();
    db.with_conn(move |conn| {
        let enc = store.secret_store()?.encrypt(&encode(&config)?)?;
        if let Some(id) = id {
            if conn.execute(
                "UPDATE hub_channels SET name=?4, config_enc=?5, updated_at=?6,
                        preview_hash=NULL, preview_until=NULL
                 WHERE user_id=?1 AND id=?2 AND kind=?3",
                params![owner,id,kind,name,enc,now_unix()],
            )? != 1 { return Err(unavailable()); }
            Ok(id)
        } else {
            conn.execute("INSERT INTO hub_channels(user_id,kind,name,config_enc,updated_at) VALUES (?1,?2,?3,?4,?5)",
                params![owner,kind,name,enc,now_unix()])?;
            Ok(conn.last_insert_rowid())
        }
    }).await
}

async fn list(access: Access) -> Reply {
    let owner = access.user_id;
    let items = access.state.db.with_conn(move |conn| {
        let mut stmt = conn.prepare("SELECT id,kind,name,updated_at FROM hub_channels WHERE user_id=?1 ORDER BY id DESC")?;
        let rows = stmt.query_map([owner], |r| Ok(json!({"id":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,
            "name":r.get::<_,String>(2)?,"updated_at":r.get::<_,i64>(3)?})))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    Ok(Json(ApiResponse {
        data: json!({"items":items,"can_manage":access.allows("connections.manage"),"can_read_events":access.allows("bots.read")}),
    }))
}

async fn audited(access: &Access, action: &str, id: i64, result: Result<Value, AppError>) -> Reply {
    access
        .audit(
            action,
            &id.to_string(),
            if result.is_ok() { "success" } else { "failure" },
            json!({"error":result.as_ref().err().map(AppError::code)}),
        )
        .await;
    Ok(Json(ApiResponse { data: result? }))
}

async fn create(access: Access, payload: Payload<Input>) -> Reply {
    let result = save(&access.state.db, access.user_id, None, json_body(payload)?).await;
    let id = result.as_ref().copied().unwrap_or_default();
    audited(
        &access,
        "channels.create",
        id,
        result.map(|id| json!({"id":id})),
    )
    .await
}

async fn update(access: Access, Path(id): Path<i64>, payload: Payload<Input>) -> Reply {
    let result = save(
        &access.state.db,
        access.user_id,
        Some(id),
        json_body(payload)?,
    )
    .await;
    audited(
        &access,
        "channels.replace",
        id,
        result.map(|id| json!({"id":id})),
    )
    .await
}

async fn remove(access: Access, Path(id): Path<i64>) -> Reply {
    let owner = access.user_id;
    let result = access
        .state
        .db
        .with_conn(move |conn| {
            if conn.execute(
                "DELETE FROM hub_channels WHERE user_id=?1 AND id=?2",
                [owner, id],
            )? != 1
            {
                return Err(unavailable());
            }
            Ok(json!({"id":id}))
        })
        .await;
    audited(&access, "channels.delete", id, result).await
}

fn decode(db: &Db, enc: &str) -> Result<Config, AppError> {
    serde_json::from_str(&db.secret_store()?.decrypt(enc)?)
        .map_err(|_| AppError::Internal("无法读取连接配置".into()))
}

async fn read_only(access: &Access, id: i64, kind: &'static str) -> Result<Config, AppError> {
    let owner = access.user_id;
    let db = access.state.db.clone();
    access
        .state
        .db
        .with_conn(move |conn| {
            let enc: String = conn
                .query_row(
                    "SELECT config_enc FROM hub_channels WHERE user_id=?1 AND id=?2 AND kind=?3",
                    params![owner, id, kind],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(unavailable)?;
            decode(&db, &enc)
        })
        .await
}

async fn tools(access: Access, Path(id): Path<i64>) -> Reply {
    let Config::Mcp(catalog) = read_only(&access, id, "mcp").await? else {
        return Err(unavailable());
    };
    Ok(Json(ApiResponse {
        data: json!(catalog),
    }))
}

async fn github_tools(access: Access, Path(id): Path<i64>) -> Reply {
    if !access.allows("connections.read") {
        return Err(AppError::forbidden(
            "forbidden",
            "需要服务账号读取权限".into(),
        ));
    }
    let config = read_only(&access, id, "github").await?;
    let result = tokio::task::spawn_blocking(move || provider::github_tools(config))
        .await
        .map_err(|_| AppError::Internal("GitHub MCP 目录读取中断".into()))?;
    audited(&access, "channels.github.tools", id, result).await
}

async fn github(access: Access, Path(id): Path<i64>) -> Reply {
    let config = read_only(&access, id, "github").await?;
    let result = tokio::task::spawn_blocking(move || provider::github(config))
        .await
        .map_err(|_| AppError::Internal("GitHub 摘要任务失败".into()))?;
    audited(&access, "channels.github", id, result).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    event_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    event_id: i64,
    ticket: String,
    approved: bool,
}

fn require_events(access: &Access) -> Result<(), AppError> {
    if !access.allows("bots.read") {
        return Err(AppError::forbidden(
            "events_forbidden",
            "需要站内事件读取权限".into(),
        ));
    }
    Ok(())
}

struct Delivery {
    config: Config,
    name: String,
    text: String,
}

fn delivery(
    db: &Db,
    conn: &Connection,
    owner: i64,
    id: i64,
    event_id: i64,
) -> Result<Delivery, AppError> {
    let (enc, name, level, title): (String, String, String, String) = conn
        .query_row(
            "SELECT c.config_enc,c.name,e.level,e.title FROM hub_channels c
         JOIN hub_events e ON e.user_id=c.user_id AND e.id=?3
         WHERE c.user_id=?1 AND c.id=?2 AND c.kind IN ('telegram','slack','feishu')",
            [owner, id, event_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| not_found("notification_unavailable", "通知连接或事件不可用"))?;
    let config = decode(db, &enc)?;
    let level = match level.as_str() {
        "warning" => "警告",
        "error" => "错误",
        _ => "信息",
    };
    // No raw details, HTML mentions, bidi controls, user-provided body or URLs from configuration.
    let title: String = title
        .chars()
        .map(|c| match c {
            '<' => '＜',
            '>' => '＞',
            '@' => '＠',
            '&' => '＆',
            c if c.is_control() || unsafe_char(c) => ' ',
            c => c,
        })
        .collect();
    let text = format!("Zaook · {level} · #{event_id}\n{title}");
    Ok(Delivery { config, name, text })
}

fn binding(ticket: &str, event_id: i64, text: &str) -> String {
    sha256_hex(&format!("{ticket}:{event_id}:{text}"))
}

async fn prepare(db: &Db, owner: i64, id: i64, event_id: i64) -> Result<Value, AppError> {
    let store = db.clone();
    db.with_conn(move |conn| {
        let tx = conn.unchecked_transaction()?;
        let delivery = delivery(&store,&tx,owner,id,event_id)?;
        let target = match &delivery.config {
            Config::Telegram { target,.. } => format!("Telegram · {target}"),
            Config::Slack { target,.. } => format!("Slack · {target}"),
            Config::Feishu { .. } => "飞书 · 已保存的群机器人".into(),
            _ => return Err(unavailable()),
        };
        let ticket = random_hex(32);
        let expires = now_unix() + 120;
        tx.execute("UPDATE hub_channels SET preview_hash=?3, preview_until=?4 WHERE user_id=?1 AND id=?2",
            params![owner,id,binding(&ticket,event_id,&delivery.text),expires])?;
        tx.commit()?;
        Ok(json!({"ticket":ticket,"expires_at":expires,"target":target,"name":delivery.name,"text":delivery.text,"event_id":event_id}))
    }).await
}

async fn preview(access: Access, Path(id): Path<i64>, payload: Payload<Selection>) -> Reply {
    require_events(&access)?;
    let selection = json_body(payload)?;
    let data = prepare(&access.state.db, access.user_id, id, selection.event_id).await?;
    Ok(Json(ApiResponse { data }))
}

// Claim before making any network request. A timeout may have delivered the
// message, so even failed attempts require another preview and explicit consent.
async fn claim(db: &Db, owner: i64, id: i64, input: Approval) -> Result<Delivery, AppError> {
    if !input.approved || input.ticket.len() != 64 {
        return Err(bad("approval_required", "请预览并明确批准本次发送"));
    }
    let store = db.clone();
    db.with_conn(move |conn| {
        let tx = conn.unchecked_transaction()?;
        let delivery = delivery(&store, &tx, owner, id, input.event_id)?;
        let signature = binding(&input.ticket, input.event_id, &delivery.text);
        if tx.execute(
            "UPDATE hub_channels SET preview_hash=NULL,preview_until=NULL
                        WHERE user_id=?1 AND id=?2 AND preview_hash=?3 AND preview_until>?4",
            params![owner, id, signature, now_unix()],
        )? != 1
        {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "preview_expired",
                "预览已失效或已使用，请重新选择事件并确认",
            ));
        }
        tx.commit()?;
        Ok(delivery)
    })
    .await
}

async fn send(access: Access, Path(id): Path<i64>, payload: Payload<Approval>) -> Reply {
    require_events(&access)?;
    let input = json_body(payload)?;
    let event_id = input.event_id;
    let delivery = claim(&access.state.db, access.user_id, id, input).await?;
    let result =
        tokio::task::spawn_blocking(move || provider::notify(&delivery.config, &delivery.text))
            .await
            .map_err(|_| AppError::Internal("通知发送任务失败".into()))?;
    access
        .audit(
            "channels.send",
            &id.to_string(),
            if result.is_ok() { "success" } else { "failure" },
            json!({"event_id":event_id}),
        )
        .await;
    result?;
    Ok(Json(ApiResponse {
        data: json!({"sent":true,"event_id":event_id}),
    }))
}

#[cfg(test)]
mod tests;
