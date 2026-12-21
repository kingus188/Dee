use super::{Api, MISSING, snapshot::Meta};
use crate::legacy::{document, excluded, read_offline};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::path::Path;

// Provisioned offline by the operator. Neither a tool argument nor the old worktree
// can authorize its own output. There is no authenticated peer principal in status().
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Grant {
    device: String,
    pub database: String,
    conversation_id: i64,
    created_at: String,
    receipt_id: i64,
    pub meta_sha256: String,
    pub exit: String,
    pub body_sha256: String,
}

pub(super) fn grant(db: &Connection, id: &str, cid: i64) -> Api<Grant> {
    let raw: String = db
        .query_row(
            "SELECT value FROM settings WHERE key=? AND length(CAST(value AS BLOB))<=2048",
            [format!("legacy.investigation.v1.{id}")],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(MISSING)?;
    let g: Grant = serde_json::from_str(&raw).map_err(|_| MISSING)?;
    if g.device != "server"
        || g.conversation_id != cid
        || g.receipt_id <= 0
        || chrono::DateTime::parse_from_rfc3339(&g.created_at).is_err()
    {
        return Err(MISSING);
    }
    // Only a direct, plain web request in the restored conversation. Reject even
    // a once-paired or reactivated source rather than inheriting a stale grant.
    let mut query = db.prepare(
        "SELECT 1 FROM conversations c
         JOIN submissions s ON s.conversation_id=c.id AND s.state='placed'
         JOIN entries e ON e.id=s.id AND e.conversation_id=c.id
         WHERE c.id=?1 AND c.created_at=?2 AND c.channel='web' AND c.removed=0
         AND c.archived_at IS NULL AND c.fork_of IS NULL AND c.fork_at IS NULL
         AND e.kind='user' AND e.extra='{}' AND e.text=?3
         AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?1 AND kind='user' AND id>s.id)
         AND NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source='conv:'||?1 AND (revision IS NOT 0 OR revoked_at IS NOT NULL))
         AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||?1)
         AND NOT EXISTS(SELECT 1 FROM desktop_sessions WHERE conversation_id=?1)
         AND NOT EXISTS(SELECT 1 FROM peer_jobs WHERE owner=?1
            OR payload->>'$.sourceSession.sessionId'='pi-'||?1 OR payload->>'$.targetSession.sessionId'='pi-'||?1)"
    )?;
    let allowed = query.exists(params![cid, g.created_at, format!("查看旧调查 {id}")])?;
    if !allowed {
        return Err(MISSING);
    }
    Ok(g)
}

pub(super) fn verify(root: &Path, g: &Grant, meta: &Meta) -> Api<()> {
    let cid = g.conversation_id;
    let receipt = format!(
        "已开始，任务 ID：{}，分支 {}（基于 {}@{} 的已提交代码，本地未提交改动不在内）。",
        meta.id, meta.branch, meta.repo, meta.base
    );
    let ok = read_offline(&root.join("agent.sqlite"), |old| {
        original(old, cid, &g.created_at, g.receipt_id, &receipt)
    })
    .map_err(|_| MISSING)?;
    if !ok {
        return Err(MISSING);
    }
    Ok(())
}

fn original(
    old: &Connection,
    cid: i64,
    created_at: &str,
    receipt_id: i64,
    receipt: &str,
) -> rusqlite::Result<bool> {
    if !old.prepare("SELECT 1 FROM durable_schema WHERE singleton=1 AND version=1
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name IN
            ('durable_schema','documents','document_revisions','source_lifecycle','source_message_revocations','entries','conversations','tasks'))")?.exists([])?{
            return Ok(false)
        }
    let Some(index) = document(old, "app.index")? else {
        return Ok(false);
    };
    let Some(items) = index["items"].as_array() else {
        return Ok(false);
    };
    let mut matches = items.iter().filter(|v| v["id"] == cid);
    let Some(item) = matches.next() else {
        return Ok(false);
    };
    if matches.next().is_some()
        || item["createdAt"] != created_at
        || item.get("channel").is_some_and(|v| v != "web")
        || ["forkOf", "forkAtEntry", "archivedAt", "archivingAt"]
            .iter()
            .any(|k| !item[*k].is_null())
        || excluded(old, &index)?.contains(&cid)
    {
        return Ok(false);
    }
    // Match the original start receipt, never a user quotation, a status
    // lookup, a copied branch name or an owner asserted by meta.json.
    old.prepare(
            "SELECT 1 FROM conversations c JOIN entries e ON e.conversation_id=c.id
             JOIN tasks t ON t.conversation_id=c.id AND t.id=e.record->>'byTaskId'
             WHERE c.id=?1 AND c.owner_conversation_id IS NULL AND c.owner_task_id IS NULL
             AND json(c.record)=json_object('id',?1)
             AND t.status='terminal' AND t.kind=json_quote('pi.tool')
             AND t.record->>'id'=t.id AND t.record->>'conversationId'=c.id AND t.record->>'kind'='pi.tool'
             AND t.record->>'$.state.status'='terminal' AND t.record->>'$.input.kind'='model'
             AND t.record->>'$.input.callId'=e.record->>'$.model[0].toolCallId'
             AND e.id=?2 AND e.head IS NULL AND e.record->>'id'=e.id AND e.record->>'conversationId'=c.id
             AND json_type(e.record,'$.edits') IS NULL AND json_type(e.record,'$.head') IS NULL
             AND e.record->>'kind'='pi.tool-result' AND json_array_length(e.record,'$.model')=1
             AND e.record->>'$.model[0].role'='toolResult'
             AND e.record->>'$.model[0].toolName'='investigate_issue'
             AND json_type(e.record,'$.model[0].isError')='false'
             AND e.record->>'$.model[0].content[0].type'='text'
             AND instr(e.record->>'$.model[0].content[0].text',?3)=1
             AND NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source='conv:'||?1 AND (revision IS NOT 0 OR revoked_at IS NOT NULL))
             AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||?1)
             AND NOT EXISTS(SELECT 1 FROM tasks WHERE conversation_id=?1 AND status IS NOT 'terminal')"
        )?.exists(params![cid,receipt_id,receipt])
}
