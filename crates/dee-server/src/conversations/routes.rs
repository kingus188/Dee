use super::{
    store::{conversation, item, notes},
    submit::submit,
    view::{valid_notes, view},
};
use crate::{
    api::reply::{Reply, error},
    clock::now,
    personal,
    state::App,
    tasks,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub fn dispatch(
    app: &App,
    db: &Connection,
    method: &str,
    path: &str,
    query: &str,
    b: &Value,
    files: Value,
) -> rusqlite::Result<Reply> {
    let get = method == "GET";
    let query_value = |key: &str| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    if get
        && matches!(
            path,
            "/api/conversations/search" | "/api/conversations/search/message"
        )
    {
        return super::search::search(db, query, path.ends_with("/message"));
    }
    if path == "/api/settings/model" {
        return app.models.settings(db, (!get).then_some(b));
    }
    if get && path == "/api/info" {
        let m = app.models.model();
        return Ok((
            200,
            json!({"api":"codex","model":m.map_or("未配置模型",|m|m.model.as_str()),"configured":m.is_some(),"startedAt":app.started,"boots":app.boots,"pid":std::process::id()}),
        ));
    }
    if get && path == "/api/conversations" {
        let list = db
            .prepare("SELECT * FROM conversations WHERE removed=0 ORDER BY id DESC")?
            .query_map([], item)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return Ok((200, Value::Array(list)));
    }
    if !get
        && matches!(
            path,
            "/api/conversations" | "/api/conversations/direct" | "/api/conversations/direct/new"
        )
    {
        let direct = path.contains("/direct");
        let tx = db.unchecked_transaction()?;
        let existing = if path.ends_with("/direct") {
            tx.query_row(
                "SELECT id FROM conversations WHERE removed=0 AND archived_at IS NULL
                AND channel='web' AND fork_of IS NULL
                ORDER BY id=coalesce((SELECT CAST(value AS INTEGER) FROM settings WHERE key='direct_chat'),0) DESC,id DESC LIMIT 1",
                [], |r| r.get::<_, i64>(0),
            ).optional()?
        } else {
            None
        };
        let id = if let Some(id) = existing {
            id
        } else {
            tx.execute(
                "INSERT INTO conversations(title,created_at) VALUES(?,?)",
                params![if direct { "小 D" } else { "新对话" }, now()],
            )?;
            tx.last_insert_rowid()
        };
        if direct {
            tx.execute(
                "INSERT OR REPLACE INTO settings VALUES('direct_chat',?)",
                [id],
            )?;
        }
        tx.commit()?;
        return Ok((if direct { 200 } else { 201 }, json!({"id":id})));
    }
    let endpoint = path
        .strip_prefix("/api/conversations/")
        .and_then(|s| s.split_once('/'))
        .and_then(|(id, op)| Some((id.parse::<i64>().ok()?, op)));
    if let Some((id, op)) = endpoint {
        let Some(c) = conversation(db, id).optional()? else {
            if !get && matches!(op, "archive" | "remove" | "restore") {
                return Ok(error(400, "会话不在列表中"));
            }
            if get && op == "management" && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=? AND removed=1 AND channel='web')", [id], |r| r.get::<_,bool>(0)
            )? {
                return Ok((200, tasks::management(db, id)?));
            }
            return Ok(error(404, "会话不存在"));
        };
        if !get
            && c["channel"] == "desktop"
            && !matches!(op, "remove" | "archive" | "restore" | "status")
        {
            return Ok(error(409, "同步历史只读，请在原桌面端继续"));
        }
        if !get
            && !c["archivedAt"].is_null()
            && !matches!(
                op,
                "remove" | "restore" | "archive" | "status" | "runs/review"
            )
        {
            return Ok(error(409, "对话已归档，请先恢复"));
        }
        match (method, op) {
            ("GET", "events") => return Ok((200, view(db, id)?)),
            ("GET", "messages") => {
                let request = query_value("requestId");
                if request.is_empty() || request.len() > 100 {
                    return Ok(error(400, "消息标识无效"));
                }
                let value = db
                    .query_row(
                        "SELECT id,state FROM submissions WHERE conversation_id=? AND request_id=?",
                        params![id, request],
                        |r| {
                            let n = r.get::<_, i64>(0)?;
                            Ok(json!({"submissionId":n,"entryId":n,"status":r.get::<_,String>(1)?}))
                        },
                    )
                    .optional()?;
                return Ok((200, json!(value)));
            }
            ("POST", "messages") if app.models.model().is_some() => {
                return submit(db, id, b, files);
            }
            ("POST", "abort") => {
                db.execute("UPDATE submissions SET state='unanswered' WHERE conversation_id=? AND state IN ('placed','queued')",[id])?;
                return Ok((200, json!({"ok":true})));
            }
            ("POST", "fork") => {
                let Some(end) = b["entryId"].as_i64() else {
                    return Ok(error(400, "缺少 entryId"));
                };
                let tx = db.unchecked_transaction()?;
                if !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM entries WHERE conversation_id=? AND id=?)",
                    params![id, end],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Ok(error(404, "消息不存在"));
                }
                tx.execute("INSERT INTO conversations(title,created_at,fork_of,fork_at) SELECT '分叉：'||title,?,?,? FROM conversations WHERE id=?",params![now(),id,end,id])?;
                let child = tx.last_insert_rowid();
                tx.execute("INSERT INTO entries(conversation_id,kind,text,at,extra)
                    SELECT ?,kind,text,at,json_remove(extra,'$.turn') FROM entries WHERE conversation_id=? AND id<=?
                    ORDER BY coalesce(extra->>'turn',id),id",params![child,id,end])?;
                tx.commit()?;
                return Ok((201, json!({"id":child})));
            }
            ("POST", "status") => {
                let s = b["status"].as_str().unwrap_or("");
                if !matches!(s, "active" | "completed" | "waiting") {
                    return Ok(error(400, "对话状态无效"));
                }
                db.execute(
                    "UPDATE conversations SET status=? WHERE id=?",
                    params![s, id],
                )?;
                return Ok((200, conversation(db, id)?));
            }
            ("POST", "archive" | "remove" | "restore") => {
                if op == "archive" && !c["archivedAt"].is_null() {
                    return Ok((200, c));
                }
                if op != "restore" {
                    let tx = db.unchecked_transaction()?;
                    crate::peers::archive(&tx, id)?;
                    tasks::cancel_all(&tx, id)?;
                    tx.execute("UPDATE submissions SET state='unanswered' WHERE conversation_id=? AND state IN ('placed','queued')",[id])?;
                    tx.execute(
                        "UPDATE conversations SET archived_at=?,removed=? WHERE id=?",
                        params![now(), op == "remove", id],
                    )?;
                    tx.commit()?;
                    if op == "remove" {
                        return Ok((200, json!({"id":id,"removed":true})));
                    }
                } else {
                    db.execute("UPDATE conversations SET archived_at=NULL WHERE id=?", [id])?;
                }
                return Ok((200, conversation(db, id)?));
            }
            (_, "notes") => {
                let old = notes(db, id)?;
                if get {
                    return Ok((200, old));
                }
                if !valid_notes(&b["notes"]) {
                    return Ok(error(400, "笔记格式或长度无效"));
                }
                if b["notes"] != old && b["base"] != old {
                    return Ok(error(409, "笔记已变化，请重新读取"));
                }
                db.execute(
                    "UPDATE conversations SET notes=? WHERE id=?",
                    params![b["notes"].to_string(), id],
                )?;
                return Ok((200, b["notes"].clone()));
            }
            _ => {}
        }
    }
    if !get
        && app.models.model().is_none()
        && (path.ends_with("/messages")
            || path.ends_with("/background")
            || path.ends_with("/goals")
            || path.ends_with("/schedules")
            || path.ends_with("/resume"))
    {
        return Ok(error(409, "请在服务器配置模型，然后重启后端"));
    }
    let full = if query.is_empty() {
        path.into()
    } else {
        format!("{path}?{query}")
    };
    Ok(crate::notifications::dispatch(db, method, &full, b)
        .or_else(|| tasks::dispatch(db, method, path, b))
        .or_else(|| personal::dispatch(db, method, &full, b))
        .unwrap_or_else(|| error(404, "接口不存在")))
}
