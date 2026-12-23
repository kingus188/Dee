use chrono::Utc;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

mod knowledge;
mod model;
#[cfg(test)]
mod tests;
pub use model::{instructions, tool, tools};

pub fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS personal_items (
            id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('memory','skills')),
            request_id TEXT, conversation_id INTEGER,
            item TEXT NOT NULL CHECK(json_valid(item)), UNIQUE(kind, request_id)
        )",
    )
}

#[derive(Debug)]
struct Failure(u16, &'static str);
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self(500, "个人数据读写失败")
    }
}
fn bad(message: &'static str) -> Failure {
    Failure(400, message)
}
type Outcome<T> = Result<T, Failure>;

fn field<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj[key].as_str().unwrap_or_default().trim()
}

fn length(s: &str) -> usize {
    s.encode_utf16().count()
}

fn clip(s: &str, mut limit: usize) -> &str {
    for (offset, ch) in s.char_indices() {
        if ch.len_utf16() > limit {
            return &s[..offset];
        }
        limit -= ch.len_utf16();
    }
    s
}

pub(crate) fn secret(text: &str) -> bool {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)sk-[a-z0-9_-]{16,}|gh[pousr]_[a-z0-9]{20,}|github_pat_[a-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[a-z0-9-]{10,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|\bBearer\s+[a-z0-9._~+/-]{20,}|(?:password|passwd|secret|token|api[_-]?key|密码|密钥)\s*[:=：]\s*\S{6,}"
    ).unwrap()
    });
    SECRET.is_match(text)
}

fn normalized(kind: &str, input: &Value) -> Outcome<Value> {
    if kind == "memory" {
        let text = field(input, "text")
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if !(1..=280).contains(&length(&text)) {
            return Err(bad("记忆必须是 1～280 字"));
        }
        if secret(&text) {
            return Err(bad("记忆里不能包含密码、密钥或令牌"));
        }
        return Ok(json!({"text":text}));
    }
    let name = field(input, "name");
    let description = field(input, "description");
    let body = field(input, "body");
    if !(1..=40).contains(&length(name)) || name.contains(['/', '\n', '\r']) {
        return Err(bad("技能名称必须是 1～40 字，且不能包含斜杠"));
    }
    if !(1..=180).contains(&length(description)) {
        return Err(bad("技能说明必须是 1～180 字"));
    }
    if !(1..=4000).contains(&length(body)) {
        return Err(bad("技能正文必须是 1～4000 字"));
    }
    if secret(&format!("{name}\n{description}\n{body}")) {
        return Err(bad("技能里不能包含密码、密钥或令牌"));
    }
    Ok(json!({"name":name,"description":description,"body":body}))
}

fn parse_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn items(db: &Connection, kind: &str, approved_only: bool) -> rusqlite::Result<Vec<Value>> {
    db.prepare(
        "SELECT item FROM personal_items WHERE kind=?1
        AND (NOT ?2 OR item->>'status'='approved') ORDER BY rowid",
    )?
    .query_map((kind, approved_only), parse_item)?
    .collect()
}

fn check_capacity(db: &Connection, kind: &str, status: &str) -> Outcome<()> {
    let (limit, message) = match (kind, status) {
        ("memory", "approved") => (30, "已确认记忆已满，请先撤回一些"),
        ("memory", "pending") => (40, "待确认记忆已满，请先处理"),
        ("skills", "approved") => (20, "已确认技能已满，请先撤回一些"),
        ("skills", "pending") => (20, "待确认技能已满，请先处理"),
        _ => return Ok(()),
    };
    let count: i64 = db.query_row(
        "SELECT count(*) FROM personal_items WHERE kind=? AND item->>'status'=?",
        (kind, status),
        |r| r.get(0),
    )?;
    if count >= limit {
        return Err(bad(message));
    }
    Ok(())
}

fn duplicate(db: &Connection, kind: &str, item: &Value, except: &str) -> Outcome<Option<Value>> {
    let key = if kind == "memory" { "text" } else { "name" };
    let found = db
        .query_row(
            "SELECT item FROM personal_items WHERE kind=? AND id<>?
        AND item->>'status'<>'rejected' AND item->>?=?",
            (kind, except, key, field(item, key)),
            parse_item,
        )
        .optional()?;
    if found.is_some() {
        if kind == "skills" {
            return Err(bad("已有同名技能"));
        }
        if !except.is_empty() {
            return Err(bad("已有相同记忆"));
        }
    }
    Ok(found)
}

fn create(db: &Connection, kind: &str, body: &Value, conversation: Option<i64>) -> Outcome<Value> {
    let request = match &body["requestId"] {
        _ if conversation.is_some() => None,
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) if matches!(s.as_str(), "__proto__" | "prototype" | "constructor") => {
            return Err(bad("requestId 使用了保留名称"));
        }
        Value::String(s) if length(s) <= 100 => Some(s),
        _ => return Err(bad("requestId 必须是不超过 100 字的字符串")),
    };
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if let Some(key) = request
        && let Some(previous) = tx
            .query_row(
                "SELECT item FROM personal_items WHERE kind=? AND request_id=?",
                (kind, key),
                parse_item,
            )
            .optional()?
    {
        return Ok(previous);
    }
    let mut item = normalized(kind, body)?;
    if let Some(previous) = duplicate(&tx, kind, &item, "")? {
        return Ok(previous);
    }
    let agent = conversation.is_some();
    let status = if agent { "pending" } else { "approved" };
    check_capacity(&tx, kind, status)?;
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().timestamp_millis();
    item["id"] = json!(id);
    item["status"] = json!(status);
    item["source"] = json!(if agent { "agent" } else { "user" });
    item["createdAt"] = json!(now);
    item["decidedAt"] = json!((!agent).then_some(now));
    if kind == "memory" {
        item["revision"] = json!(1);
        item["history"] = json!([]);
        item["updatedAt"] = json!(now);
        // A conversation alone cannot identify the originating user message.
        item["provenance"] =
            json!({"conversationId":null,"messageId":null,"quote":null,"quoteTruncated":false});
        tx.execute("DELETE FROM personal_items WHERE rowid IN (SELECT rowid FROM personal_items
            WHERE kind='memory' AND item->>'status'='rejected' ORDER BY rowid DESC LIMIT -1 OFFSET 20)",[])?;
    }
    tx.execute(
        "INSERT INTO personal_items(id,kind,request_id,conversation_id,item) VALUES(?,?,?,?,?)",
        params![id, kind, request, conversation, item.to_string()],
    )?;
    tx.commit()?;
    Ok(item)
}

fn revise(item: &mut Value, now: i64) -> Outcome<()> {
    let revision = item["revision"].as_u64().ok_or(bad("记忆版本无效"))?;
    let old = json!({"revision":revision,"text":item["text"],"status":item["status"],"source":item["source"],
        "provenance":item["provenance"],"changedAt":item["updatedAt"]});
    let history = item["history"].as_array_mut().ok_or(bad("记忆历史无效"))?;
    history.push(old);
    if history.len() > 20 {
        history.remove(0);
    }
    item["revision"] = json!(revision + 1);
    item["updatedAt"] = json!(now);
    Ok(())
}

fn change(db: &Connection, kind: &str, id: &str, action: &str, body: &Value) -> Outcome<Value> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let memory = kind == "memory";
    let missing = if memory {
        "记忆不存在"
    } else {
        "技能不存在"
    };
    let mut item = tx
        .query_row(
            "SELECT item FROM personal_items WHERE kind=? AND id=?",
            (kind, id),
            parse_item,
        )
        .optional()?
        .ok_or(bad(missing))?;
    let now = Utc::now().timestamp_millis();
    if action == "edit" {
        if let Some(base) = body.get("base") {
            let stale = if memory {
                base["text"] != item["text"]
                    || base.get("revision").is_some_and(|v| v != &item["revision"])
            } else {
                ["name", "description", "body"]
                    .iter()
                    .any(|k| base[*k] != item[*k])
            };
            if stale || base["status"] != item["status"] {
                return Err(Failure(
                    409,
                    if memory {
                        "记忆已更新，请重新载入后再保存"
                    } else {
                        "技能已更新，请重新载入后再保存"
                    },
                ));
            }
        }
        if item["status"] == "rejected" {
            return Err(bad(missing));
        }
        let next = normalized(kind, body)?;
        if memory && next["text"] == item["text"] {
            return Ok(item);
        }
        duplicate(&tx, kind, &next, id)?;
        if memory {
            revise(&mut item, now)?;
        }
        for (key, value) in next.as_object().unwrap() {
            item[key] = value.clone();
        }
    } else {
        let status = if action == "approve" {
            "approved"
        } else {
            "rejected"
        };
        if item["status"] == status {
            return Ok(item);
        }
        if status == "approved" {
            duplicate(&tx, kind, &item, id)?;
            check_capacity(&tx, kind, status)?;
        }
        if memory {
            revise(&mut item, now)?;
        }
        item["status"] = json!(status);
        item["decidedAt"] = json!(now);
    }
    tx.execute(
        "UPDATE personal_items SET item=? WHERE id=?",
        (item.to_string(), id),
    )?;
    tx.commit()?;
    Ok(item)
}

fn snapshot(db: &Connection) -> Outcome<Value> {
    let memory = items(db, "memory", false)?;
    let skills = items(db, "skills", false)?;
    let knowledge = knowledge::Vault::configured()?.status();
    Ok(json!({"memory":memory,"skills":skills,"knowledge":knowledge}))
}

pub fn dispatch(db: &Connection, method: &str, path: &str, body: &Value) -> Option<(u16, Value)> {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let param = |key: &str| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let (code, result) = match (method, route) {
        ("GET", "/api/personal") => (200, snapshot(db)),
        ("GET", "/api/knowledge/search") => (
            200,
            knowledge::Vault::configured()
                .and_then(|v| v.search(&param("q"), param("history") == "1")),
        ),
        ("GET", "/api/knowledge/read") => (
            200,
            knowledge::Vault::configured()
                .and_then(|v| v.read(&param("path"), param("line").parse().unwrap_or(1))),
        ),
        ("POST", _) => {
            let parts: Vec<_> = route.strip_prefix("/api/personal/")?.split('/').collect();
            let (kind, rest) = parts.split_first()?;
            if !matches!(*kind, "memory" | "skills") {
                return None;
            }
            let (code, result) = match rest {
                [] => (201, create(db, kind, body, None)),
                [id, action]
                    if matches!(*action, "approve" | "reject" | "edit")
                        && !id.is_empty()
                        && id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'|b'-')) =>
                {
                    (200, change(db, kind, id, action, body))
                }
                _ => return None,
            };
            (code, result.map(|item| json!({"item":item})))
        }
        _ => return None,
    };
    Some(match result {
        Ok(data) => (code, data),
        Err(Failure(status, message)) => (status, json!({"error":message})),
    })
}
