use crate::{
    api::reply::{Reply, error, failure},
    state::App,
};
use axum::{
    Json,
    body::Bytes,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, Result, params};
use serde_json::{Value, json};
use std::sync::Arc;
use subtle::ConstantTimeEq;

mod owner;
mod settings;
mod worker;
pub use worker::work;
#[cfg(test)]
mod tests;

pub fn init(db: &Connection) -> Result<()> {
    // No rows in conversations, entries or submissions. A reply and its delivery state
    // share the inbound row, so a committed answer cannot be enqueued twice.
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS wechat_bindings(
            id INTEGER PRIMARY KEY, binding TEXT NOT NULL, wxid TEXT NOT NULL,
            UNIQUE(binding,wxid));
        CREATE TABLE IF NOT EXISTS wechat_messages(
            id INTEGER PRIMARY KEY, peer INTEGER NOT NULL REFERENCES wechat_bindings(id),
            message_id TEXT NOT NULL, message TEXT NOT NULL, quote TEXT NOT NULL,
            reply TEXT, state TEXT NOT NULL DEFAULT 'queued',
            attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0,
            UNIQUE(peer,message_id));
        CREATE INDEX IF NOT EXISTS wechat_due ON wechat_messages(state,next_at);
        CREATE INDEX IF NOT EXISTS wechat_history ON wechat_messages(peer,id);
        CREATE TABLE IF NOT EXISTS wechat_owner_turns(
            message INTEGER PRIMARY KEY REFERENCES wechat_messages(id) ON DELETE CASCADE,
            accepted_at INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS wechat_parts(
            message INTEGER NOT NULL REFERENCES wechat_messages(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL, text TEXT NOT NULL, sent INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(message,seq));
        CREATE INDEX IF NOT EXISTS wechat_unsent ON wechat_parts(message,seq) WHERE sent=0;
        CREATE TABLE IF NOT EXISTS app_wechat_settings(
            id INTEGER PRIMARY KEY CHECK(id=1), config TEXT NOT NULL);
        CREATE TEMP TABLE IF NOT EXISTS wechat_boot AS SELECT config FROM app_wechat_settings WHERE id=1;
    ")
}

pub fn dispatch(app: &App, method: &str, path: &str, b: &Value) -> Option<(u16, Value)> {
    let result = match (method, path) {
        ("GET" | "POST", "/api/settings/wechat") => {
            settings::edit(&app.locked(), (method == "POST").then_some(b))
        }
        ("GET", "/api/wechat/status") => {
            let db = app.locked();
            settings::active(&db).and_then(|cfg| match cfg {
                None => Ok((200, json!({"enabled":false}))),
                Some(_) => status(&db).map(|value| (200, value)),
            })
        }
        _ => return None,
    };
    Some(result.unwrap_or_else(failure))
}

fn status(db: &Connection) -> Result<Value> {
    // Negative public IDs never alias a web conversation.
    let bindings = db
        .prepare("SELECT binding,-id FROM wechat_bindings ORDER BY id")?
        .query_map([], |r| {
            Ok(json!({"binding":r.get::<_,String>(0)?,"conversationId":r.get::<_,i64>(1)?}))
        })?
        .collect::<Result<Vec<_>>>()?;
    db.query_row("SELECT count(*) FILTER(WHERE state IN ('pending','sending')),
        count(*) FILTER(WHERE state='blocked'),count(*) FILTER(WHERE state IN ('queued','generating'))
        FROM wechat_messages", [], |r| Ok(json!({"enabled":true,"bindings":bindings,
            "pending":r.get::<_,i64>(0)?,"blocked":r.get::<_,i64>(1)?,"queued":r.get::<_,i64>(2)?})))
}

pub async fn incoming(app: Arc<App>, headers: HeaderMap, body: Bytes) -> Response {
    let db = app.locked();
    let (status, value) =
        match settings::active(&db).and_then(|cfg| receive(&db, cfg.as_ref(), &headers, &body)) {
            Ok(reply) => reply,
            Err(_) => error(503, "微信消息暂未接收，请重试"),
        };
    (
        StatusCode::from_u16(status).expect("valid HTTP status"),
        [(header::CACHE_CONTROL, "no-store")],
        Json(value),
    )
        .into_response()
}

fn receive(
    db: &Connection,
    config: Option<&settings::Config>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Reply> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let valid = config.zip(auth.next()).is_some_and(|(cfg, value)| {
        auth.next().is_none()
            && bool::from(
                format!("Bearer {}", cfg.webhook_key)
                    .as_bytes()
                    .ct_eq(value.as_bytes()),
            )
    });
    if !valid {
        return Ok(error(401, "微信通道未启用或令牌不正确"));
    }
    if body.len() > 100_000 {
        return Ok(error(413, "请求太大"));
    }
    let Ok(Value::Object(input)) = serde_json::from_slice(body) else {
        return Ok(error(400, "消息体必须为 JSON 对象"));
    };
    let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default();
    let id = field("message_id");
    let binding = field("binding");
    let wxid = field("from_wxid");
    if !(1..=32).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(error(400, "message_id 不合法"));
    }
    if !(1..=32).contains(&binding.len())
        || !binding
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Ok(error(400, "binding 不合法"));
    }
    if wxid.trim().is_empty()
        || wxid.chars().any(char::is_control)
        || wxid.encode_utf16().count() > 256
    {
        return Ok(error(400, "from_wxid 不合法"));
    }
    let text = field("text").trim();
    let voice = field("voice_text").trim();
    if [text, voice]
        .iter()
        .any(|s| s.encode_utf16().count() > 8000)
    {
        return Ok(error(400, "消息超出长度限制"));
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(text.to_owned());
    }
    if !voice.is_empty() && voice != text {
        parts.push(voice.to_owned());
    }
    if let Some(media) = input
        .get("media")
        .and_then(Value::as_array)
        .filter(|m| !m.is_empty())
    {
        let kinds = media
            .iter()
            .take(8)
            .map(|m| {
                m["type"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("附件")
            })
            .collect::<Vec<_>>()
            .join("、");
        parts.push(format!(
            "[微信附件：{kinds}。当前版本尚不能查看附件内容，请明确告知用户需要文字描述。]"
        ));
    }
    if parts.is_empty() {
        return Ok((202, json!({"ok":true,"ignored":true})));
    }
    let message = truncate(&parts.join("\n"), 8000);
    let quote = truncate(&field("quote").trim().replace('\r', ""), 1000);
    let tx = db.unchecked_transaction()?;
    tx.execute("INSERT INTO wechat_bindings(binding,wxid) VALUES(?,?) ON CONFLICT(binding,wxid) DO NOTHING",params![binding,wxid])?;
    let peer: i64 = tx.query_row(
        "SELECT id FROM wechat_bindings WHERE binding=? AND wxid=?",
        params![binding, wxid],
        |r| r.get(0),
    )?;
    let inserted = tx.execute(
        "INSERT INTO wechat_messages(peer,message_id,message,quote) VALUES(?,?,?,?)
        ON CONFLICT(peer,message_id) DO NOTHING",
        params![peer, id, message, quote],
    )?;
    if inserted != 0 {
        if binding == "primary" && quote.is_empty() && owner::approved(wxid, body) {
            tx.execute(
                "INSERT INTO wechat_owner_turns(message,accepted_at) VALUES(?,unixepoch())",
                [tx.last_insert_rowid()],
            )?;
        }
        // A fresh inbound context only refreshes this sender's retry window.
        tx.execute(
            "UPDATE wechat_messages SET next_at=0 WHERE peer=? AND state='pending'",
            [peer],
        )?;
    }
    let submission: i64 = tx.query_row(
        "SELECT id FROM wechat_messages WHERE peer=? AND message_id=?",
        params![peer, id],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok((
        202,
        json!({"ok":true,"conversationId":-peer,"submissionId":-submission}),
    ))
}

fn truncate(text: &str, mut units: usize) -> String {
    text.chars()
        .take_while(|ch| {
            if ch.len_utf16() > units {
                return false;
            }
            units -= ch.len_utf16();
            true
        })
        .collect()
}
