use super::{message::Message, *};

#[derive(PartialEq)]
pub(super) struct Issue {
    item: Value,
    revisions: Vec<Revision>,
    pub(super) messages: Vec<Message>,
}

#[derive(PartialEq, serde::Deserialize)]
struct Revision {
    source: String,
    revision: i64,
    #[serde(default)]
    legacy: i64,
}

impl Issue {
    pub(super) fn result(mut self, verified: bool) -> Value {
        if !verified {
            self.item["sourceStatus"] = json!("invalidated");
        }
        json!({"item":self.item,"sourceCheck":if verified {"verified"} else {"invalidated"},
            "deliveryCheck":"unconfirmed"})
    }
}

fn current(
    local: &Connection,
    old: Option<&Connection>,
    frozen: &Connection,
    refs: &[Revision],
) -> Read<bool> {
    if refs.is_empty() || !has_table(frozen, "source_lifecycle")? {
        return Ok(false);
    }
    for r in refs {
        let Some(chat) = r.source.strip_prefix("teams:") else {
            return Ok(false);
        };
        // Rust's ledger starts at zero, independently of the frozen legacy revision.
        let (revision, legacy) = if std::ptr::eq(local, frozen) {
            (r.revision, r.legacy)
        } else {
            (0, r.revision)
        };
        if messages::chat_url(chat).is_err()
            || r.revision < 0
            || !messages::permitted(Some(local), chat, None)?
            || !messages::permitted(old, chat, None)?
            || messages::revision(Some(local), Some(chat))? != revision
            || messages::revision(old, Some(chat))? != legacy
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sources(
    local: &Connection,
    old: Option<&Connection>,
    frozen: &Connection,
    ids: &[String],
    refs: &[Revision],
) -> Read<Vec<Message>> {
    let sql = if std::ptr::eq(local, frozen) {
        "SELECT chat_id,text FROM teams_notification_members WHERE message_id=?"
    } else if !has_table(frozen, "teams_messages")? {
        return Ok(vec![]);
    } else if frozen
        .column_exists(None, "teams_messages", "source_stale")
        .map_err(failure)?
    {
        "SELECT chat_id,text FROM teams_messages WHERE id=? AND source_stale=0"
    } else {
        "SELECT chat_id,text FROM teams_messages WHERE id=?"
    };
    let mut stmt = frozen.prepare(sql).map_err(failure)?;
    let mut messages = Vec::new();
    for (i, key) in ids.iter().enumerate() {
        if ids[..i].contains(key) {
            return Ok(vec![]);
        }
        let Some((chat, body)) = stmt
            .query_row([key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()
            .map_err(failure)?
        else {
            return Ok(vec![]);
        };
        let Some(mid) = key.strip_prefix(&chat).and_then(|s| s.strip_prefix(':')) else {
            return Ok(vec![]);
        };
        if !refs
            .iter()
            .any(|r| r.source.strip_prefix("teams:") == Some(&chat))
            || id(&json!(mid)).is_err()
            || mid.contains(['/', '\\', '%', '\u{fffd}'])
            || !messages::permitted(old, &chat, Some(mid))?
            || !messages::permitted(Some(local), &chat, Some(mid))?
        {
            return Ok(vec![]);
        }
        let mut url = messages::chat_url(&chat)?;
        url.path_segments_mut().map_err(|_| incomplete())?.push(mid);
        messages.push(Message {
            chat,
            mid: mid.to_owned(),
            body,
            url,
        });
    }
    if refs.iter().any(|r| {
        !messages
            .iter()
            .any(|m| r.source.strip_prefix("teams:") == Some(&m.chat))
    }) {
        return Ok(vec![]);
    }
    Ok(messages)
}

fn read_issues(
    store: &Store<'_>,
    target: Option<&str>,
    owner: Option<&str>,
) -> Read<(Vec<Issue>, bool)> {
    let old = legacy(store.legacy)?;
    let local = store.lock()?;
    let transaction = old
        .as_ref()
        .map(Connection::unchecked_transaction)
        .transpose()
        .map_err(failure)?;
    let old = transaction.as_deref();
    if let Some(me) = owner {
        messages::owner(old, me).map_err(|_| incomplete())?;
        messages::owner(Some(&local), me).map_err(|_| incomplete())?;
    }
    let mut issues = Vec::new();
    for frozen in [Some(&*local), old].into_iter().flatten() {
        if !has_table(frozen, "teams_notification_batches")? {
            continue;
        }
        let revisions = if frozen
            .column_exists(None, "teams_notification_batches", "source_revisions")
            .map_err(failure)?
        {
            "source_revisions"
        } else {
            "NULL"
        };
        let mut stmt = frozen
            .prepare(&format!(
                "SELECT id,status,created_at,message_ids,{revisions}
        FROM teams_notification_batches WHERE status IN ('sending','unknown')
        ORDER BY created_at,id LIMIT 101"
            ))
            .map_err(failure)?;
        let mut rows = stmt.query([]).map_err(failure)?;
        while let Some(row) = rows.next().map_err(failure)? {
            let key: String = row.get(0).map_err(failure)?;
            let state: String = row.get(1).map_err(failure)?;
            let at: i64 = row.get(2).map_err(failure)?;
            let ids: Vec<String> = serde_json::from_str(&row.get::<_, String>(3).map_err(failure)?)
                .map_err(|_| incomplete())?;
            if !valid_id(&key) || ids.is_empty() {
                return Err(incomplete());
            }
            let raw: Option<String> = row.get(4).map_err(failure)?;
            let refs: Vec<Revision> = raw
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            // The legacy collector froze at most twelve messages per batch.
            let valid =
                ids.len() <= 12 && refs.len() <= ids.len() && current(&local, old, frozen, &refs)?;
            let messages = if valid && target == Some(&key) {
                sources(&local, old, frozen, &ids, &refs)?
            } else {
                vec![]
            };
            let item = json!({"id":key,"state":state,"createdAt":at,"sourceCount":ids.len(),
            "sourceStatus":if valid {"current"} else {"invalidated"},"receipt":"unavailable"});
            issues.push(Issue {
                item,
                revisions: refs,
                messages,
            });
        }
    }
    issues.sort_by(|a, b| {
        a.item["createdAt"]
            .as_i64()
            .cmp(&b.item["createdAt"].as_i64())
            .then_with(|| text(&a.item["id"]).cmp(text(&b.item["id"])))
    });
    let truncated = issues.len() > 100;
    issues.truncate(100);
    issues.retain(|i| target.is_none_or(|t| i.item["id"] == t));
    Ok((issues, truncated))
}

pub(super) fn list(store: &Store<'_>, available: bool) -> Read<Value> {
    let (issues, truncated) = read_issues(store, None, None)?;
    let items: Vec<_> = issues.into_iter().map(|v| v.item).collect();
    Ok(json!({"available":available,"items":items,"truncated":truncated}))
}

pub(super) fn issue(store: &Store<'_>, key: &str, owner: Option<&str>) -> Read<Issue> {
    read_issues(store, Some(key), owner)?
        .0
        .pop()
        .ok_or_else(|| error(409, "该提醒已不在结果未知列表，请刷新后核对"))
}
