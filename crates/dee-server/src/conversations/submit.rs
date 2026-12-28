use super::store::{add, pending};
use crate::api::reply::{Reply, error};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(crate) fn submit(db: &Connection, id: i64, b: &Value, files: Value) -> rusqlite::Result<Reply> {
    let request = b["requestId"].as_str();
    if (!b["requestId"].is_null() && request.is_none())
        || request.is_some_and(|s| s.is_empty() || s.len() > 100)
    {
        return Ok(error(400, "消息标识无效"));
    }
    let text = b["text"].as_str().unwrap_or("").trim();
    if (text.is_empty() && files["attachments"].is_null()) || text.encode_utf16().count() > 8000 {
        return Ok(error(400, "消息为空或过长"));
    }
    if let Some((existing,original,extra))=db.query_row("SELECT s.id,e.text,e.extra FROM submissions s JOIN entries e ON e.id=s.id WHERE s.conversation_id=? AND request_id=?",params![id,request],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?{
        if original!=text || serde_json::from_str::<Value>(&extra).map_err(|_|rusqlite::Error::InvalidQuery)?!=files{return Ok(error(409,"消息标识已经用于其他内容"))}
        return Ok((202,json!({"submissionId":existing})))
    }
    if !b["mode"].is_null() && !matches!(b["mode"].as_str(), Some("followUp" | "steer")) {
        return Ok(error(400, "消息模式无效"));
    }
    let (busy, queued) = pending(db, id)?;
    if queued >= 16 {
        return Ok(error(409, "待处理消息已达上限"));
    }
    let tx = db.unchecked_transaction()?;
    // Interrupt generation only. Once a tool has started, keep its receipt before continuing.
    if busy && b["mode"] == "steer" && queued == 0 {
        tx.execute("UPDATE submissions SET state='unanswered' WHERE conversation_id=?1 AND state='placed'
            AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?1 AND id>submissions.id AND json_extract(extra,'$.toolCalls') IS NOT NULL)",[id])?;
    }
    let entry = add(&tx, id, "user", text, files)?;
    tx.execute(
        "INSERT INTO submissions VALUES(?,?,?,'queued')",
        params![entry, id, request],
    )?;
    tx.execute(
        "UPDATE conversations SET title=? WHERE id=? AND title IN ('小 D','新对话')",
        params![
            text.lines()
                .next()
                .unwrap_or("附件")
                .chars()
                .take(40)
                .collect::<String>(),
            id
        ],
    )?;
    tx.commit()?;
    Ok((202, json!({"submissionId":entry})))
}
