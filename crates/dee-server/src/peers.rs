//! Authenticated device RPC. Device IDs route jobs within one paired owner's account.
use crate::{
    api::reply::{Reply, error},
    clock::now,
    state::App,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

mod artifacts;
mod jobs;
mod sessions;
mod tools;
mod worker;
pub use tools::{tool, tools};
pub use worker::work;
#[cfg(test)]
mod tests;

#[derive(Debug)]
struct Failure(u16, &'static str);
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self(500, "协作数据读写失败")
    }
}
type Result<T> = std::result::Result<T, Failure>;
const INVALID: Failure = Failure(400, "协作参数无效");
const MISSING: Failure = Failure(404, "任务不存在或设备不匹配");

pub fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS peer_devices(id TEXT PRIMARY KEY, seen INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS peer_jobs(
            id TEXT PRIMARY KEY,device TEXT NOT NULL,payload TEXT NOT NULL,job TEXT NOT NULL,
            owner INTEGER REFERENCES conversations(id),origin INTEGER REFERENCES entries(id),
            expires INTEGER,revoked INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS peer_device_jobs ON peer_jobs(device);
        CREATE TABLE IF NOT EXISTS peer_files(
            id TEXT PRIMARY KEY,task TEXT NOT NULL REFERENCES peer_jobs(id),metadata TEXT NOT NULL,data BLOB NOT NULL);
        UPDATE peer_jobs SET job=json_set(job,'$.status','failed','$.result','服务重启，执行结果未确认','$.updatedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            WHERE job->>'target'='server' AND job->>'status'='running';")?;
    sessions::init(db)
}
pub fn archive(db: &Connection, cid: i64) -> rusqlite::Result<()> {
    db.execute("UPDATE peer_jobs SET revoked=1,job=CASE WHEN job->>'status' IN ('done','failed') THEN job
        ELSE json_set(job,'$.status','failed','$.updatedAt',?1,'$.result','来源或目标会话已归档','$.cancellation.requestedAt',?1) END WHERE owner=?2",params![now(),cid])?;
    Ok(())
}
pub fn param(url: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(url.split_once('?')?.1.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn uuid(id: &str) -> bool {
    id.len() == 36 && Uuid::parse_str(id).is_ok()
}
fn device(id: &str) -> bool {
    id.strip_prefix("desktop-").is_some_and(uuid)
}
fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|_| rusqlite::Error::InvalidQuery)
}
fn devices(db: &Connection) -> Result<Value> {
    let ms = Utc::now().timestamp_millis();
    let rows=db.prepare("SELECT id,seen FROM peer_devices ORDER BY seen DESC,id")?.query_map([],|r|{
        let seen=r.get::<_,i64>(1)?;
        let t=chrono::DateTime::from_timestamp_millis(seen).ok_or(rusqlite::Error::InvalidQuery)?;
        Ok(json!({"deviceId":r.get::<_,String>(0)?,"online":ms-seen<60000,"lastSeenAt":t.to_rfc3339()}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":rows}))
}
fn list(db: &Connection, d: &str) -> Result<Value> {
    let n=db.execute("INSERT INTO peer_devices(id,seen) SELECT ?1,?2 WHERE EXISTS(SELECT 1 FROM peer_devices WHERE id=?1)
        OR (SELECT count(*) FROM peer_devices)<100 ON CONFLICT(id) DO UPDATE SET seen=excluded.seen",
        params![d,Utc::now().timestamp_millis()])?;
    if n == 0 {
        return Err(Failure(409, "登记设备数量已达上限"));
    }
    let items = db
        .prepare("SELECT job FROM peer_jobs WHERE device=? ORDER BY rowid")?
        .query_map([d], decode)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":items}))
}
fn handle(db: &Connection, method: &str, url: &str, b: &Value, model: bool) -> Result<Reply> {
    let path = url.split('?').next().unwrap_or_default();
    let post = method == "POST";
    match (method, path) {
        ("GET", "/api/peers/devices") => return Ok((200, devices(db)?)),
        ("GET", "/api/peers/artifacts") => return Ok((200, artifacts::list(db, None, None)?)),
        ("GET", "/api/peers/sessions") => return Ok((200, jobs::server_sessions(db, url)?)),
        ("POST", "/api/peers/tasks" | "/api/peers/messages") => {
            if !device(text(&b["source"]))
                || b["target"] != "server"
                || (path.ends_with("/messages")
                    && (b["targetSession"].is_null() || b["sourceSession"].is_null()))
            {
                return Err(INVALID);
            }
            let item = jobs::admit(db, b, None, model)?;
            return Ok((202, json!({"item":item})));
        }
        _ => {}
    }
    let route = path.strip_prefix("/api/peers/tasks").ok_or(MISSING)?;
    let device_id = if post {
        text(&b["deviceId"]).to_owned()
    } else {
        param(url, "deviceId").unwrap_or_default()
    };
    if !device(&device_id) {
        return Err(INVALID);
    }
    if !post && route.is_empty() {
        return Ok((200, list(db, &device_id)?));
    }
    let mut parts = route.split('/').skip(1);
    let id = parts.next().filter(|s| uuid(s)).ok_or(INVALID)?;
    let mut job = db
        .query_row(
            "SELECT job FROM peer_jobs WHERE id=? AND device=?",
            params![id, device_id],
            decode,
        )
        .optional()?
        .ok_or(MISSING)?;
    let tail = parts.collect::<Vec<_>>();
    let value = match (method, tail.as_slice()) {
        ("GET", []) => json!({"item":job}),
        ("GET", ["authority"]) if job["source"] == "server" => {
            json!({"authority":jobs::authority(db,&job)?})
        }
        ("GET", ["authority"]) => return Err(Failure(403, "只能读取发给本设备的来源授权")),
        ("POST", ["cancel"]) => {
            jobs::cancel(db, &mut job)?;
            json!({"item":job})
        }
        ("POST", ["complete"]) => {
            if job["target"] != device_id {
                return Err(Failure(403, "只能提交当前设备执行的结果"));
            }
            jobs::complete(db, &mut job, b)?;
            json!({"item":job})
        }
        ("GET", ["artifacts"]) => artifacts::list(db, Some(id), None)?,
        ("GET", ["artifacts", file]) if uuid(file) => artifacts::list(db, Some(id), Some(file))?,
        ("POST", ["artifacts"]) if job["target"] == device_id && jobs::terminal(&job) => {
            artifacts::upload(db, id, b)?
        }
        ("POST", ["artifacts"]) => return Err(Failure(409, "仅执行设备可以分享已结束任务的结果")),
        _ => return Err(MISSING),
    };
    Ok((200, value))
}

pub fn dispatch(db: &Connection, method: &str, url: &str, b: &Value, model: bool) -> Reply {
    let path = url.split('?').next().unwrap_or_default();
    if (method == "POST" && matches!(path, "/api/peers/conversations" | "/api/peers/sessions"))
        || (path == "/api/peers/sessions" && param(url, "nodeId").is_some_and(|v| v != "server"))
    {
        return sessions::dispatch(db, method, url, b)
            .unwrap_or_else(|| error(404, "会话接口不存在"));
    }
    handle(db, method, url, b, model).unwrap_or_else(|Failure(status, msg)| error(status, msg))
}
