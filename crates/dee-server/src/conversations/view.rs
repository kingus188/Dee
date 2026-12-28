use super::store::{conversation, entries, notes, pending};
use crate::tasks;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(super) fn valid_notes(v: &Value) -> bool {
    let (Some(todos), Some(memos)) = (v["todos"].as_array(), v["memos"].as_array()) else {
        return false;
    };
    if todos.len() + memos.len() > 1000 || !todos.iter().all(|t| t["done"].is_boolean()) {
        return false;
    }
    let mut n = 0;
    memos
        .iter()
        .chain(todos.iter().map(|t| &t["text"]))
        .all(|t| {
            t.as_str().is_some_and(|s| {
                let len = s.encode_utf16().count();
                n += len;
                len <= 16000 && n <= 128000
            })
        })
}
pub fn view(db: &Connection, id: i64) -> rusqlite::Result<Value> {
    let c = conversation(db, id)?;
    let (pending, inbox) = pending(db, id)?;
    let management = tasks::dispatch(
        db,
        "GET",
        &format!("/api/conversations/{id}/management"),
        &json!({}),
    );
    let reminders = management
        .and_then(|(status, v)| (status == 200).then(|| v["reminders"].clone()))
        .unwrap_or_else(|| json!([]));
    let mut visible = entries(db, id, false)?;
    for entry in &mut visible {
        if let Some(obj) = entry.as_object_mut() {
            obj.remove("parts");
            obj.remove("turn");
        }
        let eid = entry["id"].clone();
        if let Some(files) = entry["attachments"].as_array_mut() {
            for file in files {
                if let Some(n) = file["index"].as_u64() {
                    file["url"] = json!(format!("/api/conversations/{id}/images/{eid}/{n}"));
                }
            }
        }
    }
    let mut live = json!({});
    if pending {
        live["generation"] = json!({"text":""});
        if let Some(raw) = db
            .query_row(
                "SELECT extra FROM entries e JOIN submissions s ON s.id=e.extra->>'turn'
             WHERE e.conversation_id=? AND s.state='placed' ORDER BY e.id DESC LIMIT 1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            let extra: Value =
                serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
            if let Some(calls) = extra["toolCalls"].as_array() {
                live["tools"] = calls.iter().map(|call| json!({
                    "name":call["name"],"callId":call["id"],"args":call["args"],"status":"running"
                })).collect();
            }
        }
    }
    let mut result = json!({"conversationId":id,"entries":visible,"busy":pending,"inbox":inbox,
      "live":live,"channel":c["channel"],"status":c["status"],"archivedAt":c["archivedAt"],
      "notes":notes(db,id)?,"usage":null,"tasks":[],"reminders":reminders,"subagents":[],"parentId":null});
    if c["channel"] == "desktop" || !c["archivedAt"].is_null() {
        result["readOnly"] = json!(true);
    }
    Ok(result)
}
pub fn image(db: &Connection, id: i64, entry: i64, index: usize) -> Option<Value> {
    conversation(db, id).ok()?;
    let raw: String = db
        .query_row(
            "SELECT extra FROM entries WHERE id=? AND conversation_id=? AND kind='user'",
            params![entry, id],
            |r| r.get(0),
        )
        .ok()?;
    let extra: Value = serde_json::from_str(&raw).ok()?;
    extra["parts"]
        .as_array()?
        .iter()
        .filter(|part| part["type"] == "image")
        .nth(index)
        .cloned()
}
