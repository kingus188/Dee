use super::*;
use task_history::History;

pub(super) struct Entry {
    pub id: i64,
    pub kind: &'static str,
    pub text: String,
    pub at: i64,
    pub extra: Value,
}

fn message(e: &Value) -> Option<&Value> {
    let [m] = e["model"].as_array()?.as_slice() else {
        return None;
    };
    Some(m)
}

fn visible(e: &Value, user: bool) -> Option<Entry> {
    if !only(e, &["id", "conversationId", "kind", "model", "byTaskId"]) {
        return None;
    }
    let m = message(e)?;
    let at = m["timestamp"].as_i64()?;
    if at <= 0 || chrono::DateTime::from_timestamp_millis(at).is_none() {
        return None;
    }
    let (text, extra) = if user {
        if e["kind"] != "pi.user"
            || m["role"] != "user"
            || !only(m, &["role", "content", "timestamp"])
        {
            return None;
        }
        files::user(&m["content"])?
    } else {
        if e["kind"] != "pi.assistant"
            || m["role"] != "assistant"
            || m["stopReason"] != "stop"
            || !only(
                m,
                &[
                    "role",
                    "content",
                    "timestamp",
                    "api",
                    "provider",
                    "model",
                    "usage",
                    "stopReason",
                    "responseId",
                    "durationMs",
                    "responseModel",
                    "providerThinkingLevel",
                    "thinkingLevel",
                    "diagnostics",
                    "rawStopReason",
                    "endTurn",
                ],
            )
        {
            return None;
        }
        let mut text = String::new();
        for part in m["content"].as_array()? {
            match part["type"].as_str()? {
                "text" if only(part, &["type", "text", "textSignature"]) => {
                    text.push_str(part["text"].as_str()?)
                }
                "thinking" => continue,
                _ => return None,
            }
        }
        if text.trim().is_empty() || text.contains('\0') || crate::personal::secret(&text) {
            return None;
        }
        (text, json!({}))
    };
    Some(Entry {
        id: e["id"].as_i64()?,
        kind: if user { "user" } else { "assistant" },
        text,
        at,
        extra,
    })
}

// A final answer can quote its tool results. Only local, instance-owned sources qualify.
fn local(name: &str) -> bool {
    matches!(
        name,
        "current_time"
            | "wait_seconds"
            | "memo"
            | "todo"
            | "list_projects"
            | "list_tasks"
            | "get_task"
            | "create_task"
            | "update_task"
            | "mark_task"
            | "mark_checklist_item"
            | "delete_task"
            | "create_project"
            | "update_project"
            | "delete_project"
            | "get_daily_report"
            | "save_daily_report"
            | "remind_me"
            | "schedule_task"
            | "delegate_background"
            | "start_goal"
            | "control_goal"
    )
}

fn task(db: &Connection, e: &Value, kind: &str) -> Db<Option<Value>> {
    let Some(tid) = e["byTaskId"].as_i64() else {
        return Ok(None);
    };
    let cid = e["conversationId"].as_i64().ok_or(INVALID)?;
    let mut q=db.prepare("SELECT record FROM tasks WHERE id=? AND conversation_id=? AND status='terminal' AND kind=?")?;
    let mut rows = q.query(params![tid, cid, json!(kind).to_string()])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let t = parse(r, 0)?;
    Ok((t["id"] == tid
        && t["kind"] == kind
        && t["conversationId"] == cid
        && t["state"]["status"] == "terminal"
        && rows.next()?.is_none())
    .then_some(t))
}

#[derive(Default)]
struct Round {
    calls: HashMap<String, (String, i64, i64)>,
    seen: HashSet<String>,
}
impl Round {
    fn intermediate(&mut self, db: &Connection, e: &Value) -> Db<bool> {
        let Some(m) = message(e) else {
            return Ok(false);
        };
        if e["kind"] == "pi.assistant"
            && m["role"] == "assistant"
            && m["stopReason"] == "toolUse"
            && self.calls.is_empty()
            && only(e, &["id", "conversationId", "kind", "model", "byTaskId"])
        {
            let (Some(generation), Some(parts)) = (e["byTaskId"].as_i64(), m["content"].as_array())
            else {
                return Ok(false);
            };
            if task(db, e, "pi.generation")?.is_none() {
                return Ok(false);
            }
            for part in parts {
                if matches!(part["type"].as_str(), Some("text" | "thinking")) {
                    continue;
                }
                let (Some(call), Some(name)) = (part["id"].as_str(), part["name"].as_str()) else {
                    return Ok(false);
                };
                if part["type"] != "toolCall"
                    || !part["arguments"].is_object()
                    || !local(name)
                    || call.is_empty()
                    || !self.seen.insert(call.into())
                {
                    return Ok(false);
                }
                self.calls.insert(
                    call.into(),
                    (name.into(), e["id"].as_i64().ok_or(INVALID)?, generation),
                );
            }
            return Ok(!self.calls.is_empty());
        }
        if e["kind"] != "pi.tool-result"
            || m["role"] != "toolResult"
            || !only(
                e,
                &["id", "conversationId", "kind", "model", "byTaskId", "data"],
            )
            || !only(&e["data"], &["diagnostics"])
        {
            return Ok(false);
        }
        let Some(call) = m["toolCallId"].as_str() else {
            return Ok(false);
        };
        let Some((name, assistant, generation)) = self.calls.remove(call) else {
            return Ok(false);
        };
        Ok(m["toolName"] == name
            && task(db, e, "pi.tool")?.is_some_and(|t| {
                t["owner"] == generation
                    && t["input"] == json!({"kind":"model","assistant":assistant,"callId":call})
            }))
    }
}

pub(super) fn read(
    db: &Connection,
    cid: i64,
    parent: Option<(i64, i64)>,
) -> Db<Option<(Vec<Entry>, History)>> {
    let mut record = json!({"id":cid});
    if let Some((owner, at)) = parent {
        record["parent"] = json!({"conversationId":owner,"at":at});
    }
    let mut q=db.prepare("SELECT record FROM conversations WHERE id=?1 AND owner_conversation_id IS NULL AND owner_task_id IS NULL
        AND NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source=?2 AND (revoked_at IS NOT NULL OR revision IS NOT 0))
        AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source=?2)
        AND NOT EXISTS(SELECT 1 FROM tasks WHERE conversation_id=?1 AND status IS NOT 'terminal')")?;
    let mut rows = q.query(params![cid, format!("conv:{cid}")])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if parse(row, 0)? != record || rows.next()?.is_some() {
        return Ok(None);
    }
    let mut history = History::read(db, cid)?;
    let mut q =
        db.prepare("SELECT id,request_id,status,record FROM submissions WHERE conversation_id=?")?;
    let mut rows = q.query([cid])?;
    let mut inputs = HashMap::new();
    let mut answers = HashMap::new();
    let mut requests = HashSet::new();
    while let Some(row) = rows.next()? {
        let sub = parse(row, 3)?;
        let (Some(key), Some(input), Some(answer)) = (
            sub["requestId"].as_str(),
            sub["entry"].as_i64(),
            sub["answer"].as_i64(),
        ) else {
            return Ok(None);
        };
        let web = web_request(key);
        if !requests.insert(key.to_owned())
            || input <= 0
            || answer <= input
            || row.get::<_, String>(2)? != "done"
            || row.get::<_, Option<String>>(1)? != Some(json!(key).to_string())
            || sub
                != json!({"id":row.get::<_,i64>(0)?,"conversationId":cid,"type":"input","requestId":key,"status":"done","entry":input,"answer":answer})
            || inputs.insert(input, (answer, key.to_owned())).is_some()
            || answers
                .insert(answer, web)
                .is_some_and(|previous| previous != web)
        {
            return Ok(None);
        }
    }
    let mut q =
        db.prepare("SELECT id,record,head FROM entries WHERE conversation_id=? ORDER BY id")?;
    let mut rows = q.query([cid])?;
    let mut result = Vec::new();
    let mut round = Round::default();
    let mut open = None;
    while let Some(row) = rows.next()? {
        let eid = row.get::<_, i64>(0)?;
        let e = parse(row, 1)?;
        if e["id"] != eid
            || e["conversationId"] != cid
            || row.get::<_, Option<i64>>(2)?.is_some()
            || e.get("head").is_some()
            || e.get("edits").is_some()
        {
            return Ok(None);
        }
        let user = if let Some((answer, key)) = inputs.remove(&eid) {
            if open.replace(answer).is_some_and(|prior| prior != answer) {
                return Ok(None);
            }
            if !web_request(&key) {
                if !history.automatic(&e, &key, answer) {
                    return Ok(None);
                }
                continue;
            }
            true
        } else if let Some(web) = answers.remove(&eid) {
            if open.take() != Some(eid) || !round.calls.is_empty() {
                return Ok(None);
            }
            if !web {
                let Some(entry) = visible(&e, false) else {
                    return Ok(None);
                };
                history.finish(eid, &entry.text);
                continue;
            }
            false
        } else {
            if (e["kind"] == "pi.system" && message(&e).is_some_and(|m| m["role"] == "system"))
                || (e["kind"] == "app.goal-report"
                    && e.get("model").is_none()
                    && history.goal(&e["data"]["goalId"]))
            {
                continue;
            }
            if open.is_none() || !round.intermediate(db, &e)? {
                return Ok(None);
            }
            continue;
        };
        let Some(entry) = visible(&e, user) else {
            return Ok(None);
        };
        result.push(entry);
    }
    Ok((inputs.is_empty() && answers.is_empty() && open.is_none()).then_some((result, history)))
}
