use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

mod calendar;
pub(crate) mod execution;
mod goals;
mod investigate;
mod model;
mod views;
mod worker;
pub use goals::{goal_step, goal_tools};
pub(crate) use investigate::confirmation;
pub use model::{tool, tools};
pub(crate) use views::management;
pub use worker::cancel_all;
#[cfg(test)]
pub(crate) use worker::{claim, execute, finish};

pub fn goal_owner(db: &Connection, run: &str) -> Result<i64, String> {
    db.query_row("SELECT i.owner FROM task_runs r JOIN task_items i ON i.id=r.task JOIN conversations c ON c.id=i.owner
        WHERE r.id=? AND r.expires>? AND r.data->>'kind'='goal' AND i.kind='goals'
        AND r.data->>'status'='running' AND i.data->>'status'='running'
        AND r.data->>'revision'=i.data->>'revision' AND r.data->>'round'=i.data->>'round'
        AND c.removed=0 AND c.archived_at IS NULL AND c.channel='web' AND c.fork_of IS NULL
        AND NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source='conv:'||c.id AND (revoked_at IS NOT NULL OR revision<>0))",
        params![run,Utc::now().timestamp_millis()],|r|r.get(0)).map_err(|_|"当前委托没有读取权限".into())
}
#[cfg(test)]
mod tests;

type Sql<T> = rusqlite::Result<T>;
type Api<T> = Result<T, Fault>;
struct Fault(u16, &'static str);
const MISSING: Fault = Fault(404, "任务不存在");
const CONFLICT: Fault = Fault(409, "任务已更新或结束，请重新载入");
const INVALID: Fault = Fault(400, "任务参数无效");

impl From<rusqlite::Error> for Fault {
    fn from(_: rusqlite::Error) -> Self {
        Fault(500, "任务存储操作失败")
    }
}

pub fn init(db: &Connection) -> Sql<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS task_items(
            id TEXT PRIMARY KEY, owner INTEGER NOT NULL, kind TEXT NOT NULL,
            data TEXT NOT NULL CHECK(json_valid(data)), due INTEGER);
        CREATE INDEX IF NOT EXISTS task_due ON task_items(due) WHERE due IS NOT NULL;
        CREATE INDEX IF NOT EXISTS task_owner ON task_items(owner,kind);
        CREATE TABLE IF NOT EXISTS task_requests(
            owner INTEGER NOT NULL, operation TEXT NOT NULL, request TEXT NOT NULL,
            task TEXT NOT NULL REFERENCES task_items(id), PRIMARY KEY(owner,operation,request));
        CREATE TABLE IF NOT EXISTS task_runs(
            id TEXT PRIMARY KEY, task TEXT NOT NULL REFERENCES task_items(id),
            data TEXT NOT NULL CHECK(json_valid(data)), expires INTEGER);
        CREATE INDEX IF NOT EXISTS task_history ON task_runs(task);
        CREATE UNIQUE INDEX IF NOT EXISTS task_active ON task_runs(task) WHERE expires IS NOT NULL;
        CREATE TABLE IF NOT EXISTS task_reviews(
            run TEXT PRIMARY KEY REFERENCES task_runs(id), revision TEXT NOT NULL, data TEXT NOT NULL);
    ")?;
    worker::recover(db)
}

fn decode(row: &rusqlite::Row<'_>, i: usize) -> Sql<Value> {
    serde_json::from_str(&row.get::<_, String>(i)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn required(v: &Value, max: usize) -> Api<&str> {
    let s = string(v).trim();
    if s.is_empty() || s.encode_utf16().count() > max {
        return Err(INVALID);
    }
    Ok(s)
}
fn key(item: &Value) -> String {
    match &item["id"] {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    }
}

fn save(db: &Connection, item: &Value) -> Sql<()> {
    let due = match string(&item["status"]) {
        "scheduled" => item["at"].as_i64(),
        "active" => item["nextAt"].as_i64(),
        "waiting_time" => item["wakeAt"].as_i64(),
        "running" => item["updatedAt"]
            .as_i64()
            .or_else(|| item["createdAt"].as_i64()),
        _ => None,
    };
    db.execute(
        "UPDATE task_items SET data=?1,due=?2 WHERE id=?3",
        params![item.to_string(), due, key(item)],
    )?;
    Ok(())
}

fn owner(db: &Connection, cid: i64, write: bool) -> Api<()> {
    let archived: bool = db
        .query_row(
            "SELECT archived_at IS NOT NULL FROM conversations WHERE id=? AND removed=0",
            [cid],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Fault(404, "对话不存在"))?;
    if write && archived {
        return Err(Fault(409, "请先恢复已归档对话"));
    }
    Ok(())
}

fn load(db: &Connection, cid: i64, kind: &str, id: &str) -> Api<Value> {
    db.query_row(
        "SELECT data FROM task_items WHERE owner=? AND kind=? AND id=?",
        params![cid, kind, id],
        |r| decode(r, 0),
    )
    .optional()?
    .ok_or(MISSING)
}

fn create(db: &Connection, cid: i64, kind: &str, b: &Value, now: i64) -> Api<Value> {
    let text = required(
        &b["text"],
        if matches!(kind, "goals" | "background") {
            4000
        } else {
            1000
        },
    )?;
    let mut item = json!({"id":Uuid::new_v4().to_string(),"text":text,"createdAt":now});
    match kind {
        "reminders" => {
            let delay = b["minutesFromNow"]
                .as_f64()
                .filter(|x| (0.25..=1440.).contains(x))
                .ok_or(INVALID)?;
            let id:i64=db.query_row("SELECT coalesce(max(CAST(id AS INTEGER)),0)+1 FROM task_items WHERE kind='reminders'",[],|r|r.get(0))?;
            item = json!({"id":id,"text":text,"at":now+(delay*60000.).round() as i64,"status":"scheduled","createdAt":now});
        }
        "schedules" => {
            item["status"] = json!("active");
            item["runs"] = json!(0);
            item["revision"] = json!(1);
            item["lastRunAt"] = Value::Null;
            calendar::configure(&mut item, b, now)?;
        }
        "background" => {
            item["status"] = json!("running");
            item["conversationId"] = json!(cid);
            item["result"] = Value::Null;
        }
        "goals" => goals::configure(db, &mut item, cid, b, now)?,
        _ => return Err(MISSING),
    }
    if matches!(kind, "schedules" | "background") && !b["daylightTaskId"].is_null() {
        let id = string(&b["daylightTaskId"]);
        if id.len() != 36 || Uuid::parse_str(id).is_err() {
            return Err(Fault(400, "无效的关联待办标识"));
        }
        item["daylightTaskId"] = json!(id);
    }
    insert(db, cid, kind, item, now)
}

fn insert(db: &Connection, cid: i64, kind: &str, item: Value, now: i64) -> Api<Value> {
    db.execute(
        "INSERT INTO task_items(id,owner,kind,data) VALUES(?,?,?,?)",
        params![key(&item), cid, kind, item.to_string()],
    )?;
    save(db, &item)?;
    if kind == "background" {
        let run_kind = if item.get("investigation").is_some() {
            "investigation"
        } else {
            "background"
        };
        worker::queue(db, cid, run_kind, &item, now)?;
    }
    Ok(item)
}

fn change(
    db: &Connection,
    cid: i64,
    kind: &str,
    id: &str,
    action: &str,
    b: &Value,
    now: i64,
) -> Api<Value> {
    let mut item = load(db, cid, kind, id)?;
    match kind {
        "goals" => goals::control(db, &mut item, action, b, now)?,
        "schedules" => {
            match (action, string(&item["status"])) {
                ("pause", "active") => item["status"] = json!("paused"),
                ("resume", "paused") => {
                    item["status"] = json!("active");
                    item["nextAt"] = json!(if item["calendar"].is_null() {
                        number(&item["nextAt"]).max(now + 60000)
                    } else {
                        calendar::next(&item["calendar"], now)?
                    });
                }
                ("cancel", "active" | "paused" | "failed") => item["status"] = json!("cancelled"),
                ("edit", "active" | "paused") => {
                    if number(&b["revision"]) < 1 {
                        return Err(INVALID);
                    }
                    if item["revision"] != b["revision"] {
                        return Err(CONFLICT);
                    }
                    calendar::configure(&mut item, b, now)?;
                }
                _ => return Err(CONFLICT),
            }
            item["revision"] = json!(number(&item["revision"]) + 1);
        }
        "reminders" => {
            if item["status"] != "scheduled" {
                return Err(CONFLICT);
            }
            item["status"] = json!("cancelled");
            if action == "edit" {
                if !b["at"].is_i64() {
                    return Err(INVALID);
                }
                if b["at"] != item["at"] {
                    return Err(CONFLICT);
                }
                save(db, &item)?;
                return create(db, cid, kind, b, now);
            }
        }
        "background" => {
            if item["status"] != "running" {
                return Err(CONFLICT);
            }
            item["status"] = json!("cancelled");
            item["finishedAt"] = json!(now);
            worker::cancel(db, id, now)?;
        }
        _ => return Err(MISSING),
    }
    save(db, &item)?;
    if let Some(fields) = item.as_object_mut() {
        fields.remove("investigation");
    }
    Ok(item)
}

fn write(db: &Connection, cid: i64, route: &[&str], b: &Value) -> Api<Value> {
    let now = Utc::now().timestamp_millis();
    let request = match &b["requestId"] {
        Value::Null => "",
        Value::String(id)
            if id.encode_utf16().count() <= 100
                && !matches!(id.as_str(), "__proto__" | "constructor" | "prototype") =>
        {
            id
        }
        _ => return Err(Fault(400, "requestId 无效")),
    };
    let operation = route.join("/");
    if !request.is_empty() {
        let prev = db
            .query_row(
                "SELECT i.data FROM task_requests r JOIN task_items i ON r.task=i.id
            WHERE r.owner=? AND r.operation=? AND r.request=?",
                params![cid, operation, request],
                |r| decode(r, 0),
            )
            .optional()?;
        if let Some(item) = prev {
            return Ok(item);
        }
    }
    let item = match route {
        [kind] => create(db, cid, kind, b, now)?,
        [kind, id, action] => change(db, cid, kind, id, action, b, now)?,
        _ => return Err(MISSING),
    };
    if !request.is_empty() {
        db.execute(
            "INSERT INTO task_requests(owner,operation,request,task) VALUES(?,?,?,?)",
            params![cid, operation, request, key(&item)],
        )?;
    }
    Ok(item)
}

fn handle(db: &Connection, parts: &[&str], post: bool, body: &Value) -> Api<(u16, Value)> {
    let tx = Transaction::new_unchecked(
        db,
        if post {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        },
    )?;
    let (cid, route) = match parts {
        ["workspace", kind] => return Ok((200, views::workspace(&tx, kind)?)),
        ["goals"] => return Ok((200, views::goals(&tx)?)),
        ["goals", id, _] => {
            let cid = tx
                .query_row(
                    "SELECT owner FROM task_items WHERE kind='goals' AND id=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(MISSING)?;
            (cid, parts)
        }
        ["conversations", id, route @ ..] => (
            id.parse::<i64>()
                .ok()
                .filter(|i| *i > 0)
                .ok_or(Fault(404, "对话不存在"))?,
            route,
        ),
        _ => return Err(MISSING),
    };
    owner(&tx, cid, post)?;
    let result = match route {
        ["management"] => views::management(&tx, cid)?,
        ["runs", "review"] => json!({"item":views::review(&tx,cid,body)?}),
        [kind, id, "runs"] => {
            load(&tx, cid, kind, id)?;
            json!({"items":views::executions(&tx,cid,Some(id))?})
        }
        _ => json!({"item":write(&tx,cid,route,body)?}),
    };
    tx.commit()?;
    Ok((if post && route.len() == 1 { 201 } else { 200 }, result))
}

pub fn dispatch(db: &Connection, method: &str, path: &str, body: &Value) -> Option<(u16, Value)> {
    let parts: Vec<_> = path
        .split('?')
        .next()?
        .strip_prefix("/api/")?
        .split('/')
        .collect();
    match (method, parts.as_slice()) {
        (
            "GET",
            ["workspace", "activities" | "attention"]
            | ["goals"]
            | ["conversations", _, "management"]
            | ["conversations", _, "schedules" | "background", _, "runs"],
        )
        | (
            "POST",
            ["goals", _, "resume" | "accept" | "cancel"]
            | [
                "conversations",
                _,
                "schedules" | "reminders" | "background" | "goals",
            ]
            | ["conversations", _, "runs", "review"]
            | [
                "conversations",
                _,
                "schedules",
                _,
                "pause" | "resume" | "cancel" | "edit",
            ]
            | ["conversations", _, "reminders", _, "edit" | "cancel"]
            | ["conversations", _, "background", _, "stop"],
        ) => {}
        _ => return None,
    }
    Some(
        handle(db, &parts, method == "POST", body)
            .unwrap_or_else(|Fault(code, msg)| (code, json!({"error":msg}))),
    )
}
