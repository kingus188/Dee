use super::authorization::authorize;
use super::*;
use uuid::Uuid;

// A cancelled future leaves the durable unknown claim in place. Resolutions
// wait for an in-flight POST; they never release a still-running request.
pub(super) static SENDING: Mutex<()> = Mutex::const_new(());

pub(super) fn configured() -> Action<(PathBuf, String)> {
    ensure(reply::enabled(), DISCONNECTED)?;
    let file = triage::source().ok_or(Fault(DISCONNECTED))?;
    let scope = triage::scope(&account(&file)?);
    Ok((file, scope))
}

fn allowed(
    db: &Connection,
    old: Option<&Connection>,
    chat: &str,
    mid: Option<&str>,
) -> Action<String> {
    ensure(
        messages::permitted(Some(db), chat, mid)? && messages::permitted(old, chat, mid)?,
        STALE,
    )?;
    Ok(json!(access::stamp(db, old, chat)?).to_string())
}

pub(super) fn unblocked(db: &Connection, old: Option<&Connection>, chat: &str) -> Action<()> {
    blocked(db, chat)?;
    for conn in [Some(db), old].into_iter().flatten() {
        for (table, query) in [
            (
                "teams_direct_replies",
                "SELECT EXISTS(SELECT 1 FROM teams_direct_replies WHERE chat_id=? AND state IN ('sending','unknown'))",
            ),
            (
                "teams_drafts",
                "SELECT EXISTS(SELECT 1 FROM teams_drafts WHERE chat_id=? AND delivery_state IN ('sending','unknown'))",
            ),
            (
                "teams_auto_reply_attempts",
                "SELECT EXISTS(SELECT 1 FROM teams_auto_reply_attempts WHERE chat_id=? AND state IN ('sending','unknown'))",
            ),
        ] {
            if has_table(conn, table)? {
                let query = if table == "teams_direct_replies" && std::ptr::eq(conn, db) {
                    "SELECT EXISTS(SELECT 1 FROM teams_direct_replies r WHERE chat_id=? AND state IN ('sending','unknown')
                        AND NOT EXISTS(SELECT 1 FROM teams_actions a WHERE a.ticket=r.request_id AND a.state='cancelled'))"
                } else {
                    query
                };
                ensure(
                    !conn.query_row(query, [chat], |r| r.get::<_, bool>(0))?,
                    BLOCKED,
                )?;
            }
        }
    }
    Ok(())
}

async fn find(store: &Store<'_>, file: &Path, who: &str) -> Action<(String, String)> {
    let mut query = String::new();
    let mut found = std::collections::HashMap::new();
    let needle = who.to_lowercase();
    ensure(!needle.trim().is_empty(), INVALID_INPUT)?;
    for _ in 0..100 {
        let page = read("/api/teams/conversations", &query, false, Some(file), store).await?;
        let rows = page["items"].as_array().ok_or(Fault(DISCONNECTED))?;
        for row in rows {
            let title = text(&row["title"]).trim();
            if !title.to_lowercase().contains(&needle) {
                continue;
            }
            let kind = match text(&row["kind"]) {
                "oneOnOne" => "私聊",
                "group" | "meeting" => "群聊",
                _ => continue,
            };
            ensure(
                !title.contains(['「', '」', '\r', '\n'])
                    && title != "未命名会话"
                    && title.encode_utf16().count() <= 256
                    && !crate::personal::secret(title),
                STALE,
            )?;
            let cid = id(&row["id"])?;
            let label = format!("{kind}「{title}」");
            ensure(
                found
                    .insert(cid.to_owned(), label.clone())
                    .is_none_or(|prev| prev == label),
                STALE,
            )?;
        }
        let Some(cursor) = page["nextCursor"].as_str() else {
            if found
                .values()
                .any(|label| name(label).to_lowercase() == needle)
            {
                found.retain(|_, label| name(label).to_lowercase() == needle);
            }
            ensure(
                found.len() == 1,
                "找不到唯一匹配的 Teams 聊天，请指定完整姓名或群名",
            )?;
            return found.into_iter().next().ok_or(Fault(STALE));
        };
        query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cursor", cursor)
            .finish();
    }
    Err(Fault("Teams 聊天分页未完成，无法唯一核对收件人"))
}

async fn recent(store: &Store<'_>, file: &Path, chat: &str) -> Action<Value> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("chatId", chat)
        .finish();
    let page = read(
        "/api/teams/conversations/messages",
        &query,
        false,
        Some(file),
        store,
    )
    .await?;
    ensure(page["chatId"] == chat && page["items"].is_array(), STALE)?;
    Ok(page["items"].clone())
}

pub(super) async fn draft(app: &App, u: &Input, who: &str, body: &str) -> Action<Value> {
    let (file, scope) = configured()?;
    let path = triage::ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &path,
    };
    let (chat, label) = find(&store, &file, who).await?;
    let messages = recent(&store, &file, &chat).await?;
    ensure(configured()? == (file, scope.clone()), STALE)?;
    let old = legacy(&path)?;
    change(&app.locked(), u, |db| {
        let stamp = allowed(db, old.as_ref(), &chat, None)?;
        unblocked(db, old.as_ref(), &chat)?;
        let mut out = save(db, u, &chat, &label, body, &scope, &stamp)?;
        if messages
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|m| matches!(text(&m["direction"]), "in" | "out"))
            .is_some_and(|m| m["direction"] == "out")
        {
            out["warning"] = json!("该聊天最近一条消息来自自己，请核对是否已回复，避免重复发送。")
        }
        Ok(out)
    })
}

pub(super) async fn send(app: &App, u: &Input, key: i64) -> Action<Value> {
    let _guard = SENDING.lock().await;
    let d = change(&app.locked(), u, |db| {
        let d = get(db, key)?;
        ensure(d.state != "unknown", UNKNOWN)?;
        authorize(db, u, &d)?;
        Ok(d)
    })?;
    let (file, scope) = configured()?;
    ensure(scope == d.scope, STALE)?;
    let path = triage::ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &path,
    };
    let (chat, label) = find(&store, &file, name(&d.label)).await?;
    ensure(chat == d.chat && label == d.label, STALE)?;
    recent(&store, &file, &chat).await?;
    let state = post(&store, &file, &scope, &chat, &d.body, |db, old| {
        approve_reply(db, old, u, &d)?;
        Ok(key)
    })
    .await?;
    Ok(
        json!({"draftId":key,"label":label,"state":state,"notice":match state{
            "sent"=>"Teams 已接受发送","rejected"=>"明确拒绝，草稿保留，需新确认",_=>UNKNOWN
        }}),
    )
}

pub(super) fn approve_reply(
    db: &Connection,
    old: Option<&Connection>,
    u: &Input,
    d: &Draft,
) -> Action<()> {
    ensure(
        Input::load(db, u.cid, u.request)? == *u
            && get(db, d.id)? == *d
            && visible(db, u.cid, u.rev, d.origin)?
            && visible(db, u.cid, u.rev, d.floor)?
            && allowed(db, old, &d.chat, None)? == d.stamp,
        STALE,
    )?;
    authorize(db, u, d)?;
    consume(db, u.request)?;
    // A rejected request still consumes this approval. The next attempt needs a fresh preview.
    db.execute(
        "UPDATE teams_actions SET floor=? WHERE id=?",
        params![u.request, d.id],
    )?;
    Ok(())
}

pub(super) fn reserve(
    db: &Connection,
    id: i64,
    ticket: &str,
    chat: &str,
    body: &str,
) -> Action<()> {
    let hash = format!("{:x}", Sha256::digest(json!([chat, body]).to_string()));
    ensure(db.execute("UPDATE teams_actions SET state='unknown',ticket=? WHERE id=? AND chat=? AND body=? AND state='pending'",
        params![ticket,id,chat,body])?==1,STALE)?;
    // Share the manual form's replay barrier without representing a tool action as user input.
    db.execute("INSERT INTO teams_direct_replies(request_id,chat_id,fingerprint,state) VALUES(?,?,?,'unknown')",
        params![ticket,chat,hash])?;
    Ok(())
}

pub(super) fn finish(
    db: &Connection,
    key: i64,
    ticket: &str,
    state: &str,
    receipt: Option<&str>,
) -> Action<()> {
    let tx = db.unchecked_transaction()?;
    ensure(
        tx.execute(
            "UPDATE teams_direct_replies SET state=? WHERE request_id=? AND state='unknown'",
            params![state, ticket],
        )? == 1,
        UNKNOWN,
    )?;
    ensure(tx.execute("UPDATE teams_actions SET state=CASE WHEN ?1='rejected' AND kind='reply' THEN 'pending' ELSE ?1 END,receipt=?2
        WHERE id=?3 AND ticket=?4 AND state='unknown'",params![state,receipt,key,ticket])?==1,UNKNOWN)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn outcome(status: Option<u16>) -> &'static str {
    match status {
        Some(200..=299) => "sent",
        Some(400..=407 | 409..=499) => "rejected",
        _ => "unknown",
    }
}

async fn post(
    store: &Store<'_>,
    file: &Path,
    scope: &str,
    chat: &str,
    body: &str,
    claim: impl FnOnce(&Connection, Option<&Connection>) -> Action<i64>,
) -> Action<&'static str> {
    let url = messages::chat_url(chat)?;
    let a = account(file)?;
    ensure(
        triage::scope(&a) == scope && reply::enabled() && !crate::personal::secret(body),
        STALE,
    )?;
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Fault(DISCONNECTED))?;
    let mut sender = Session::default();
    sender.authenticate(&client, &a, "ChatMessage.Send").await?;
    let _reader = TEAMS.lock().await;
    ensure(
        reply::enabled() && triage::source().as_deref() == Some(file) && account(file)? == a,
        STALE,
    )?;
    let ticket = Uuid::new_v4().to_string();
    let key = {
        let old = legacy(store.legacy)?;
        let db = store.lock()?;
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        unblocked(&tx, old.as_ref(), chat)?;
        let key = claim(&tx, old.as_ref())?;
        reserve(&tx, key, &ticket, chat, body)?;
        tx.commit()?;
        key
    };
    let result = client
        .post(url)
        .bearer_auth(sender.access)
        .json(&json!({"body":{"contentType":"text","content":body}}))
        .send()
        .await;
    let state = outcome(result.as_ref().ok().map(|r| r.status().as_u16()));
    if state == "unknown" {
        return Ok(state);
    }
    let receipt = match result {
        Ok(r) if state == "sent" => r.json::<Value>().await.ok().and_then(|v| {
            if v.get("chatId").is_some_and(|c| c != chat) {
                return None;
            }
            Some(format!("{chat}:{}", id(&v["id"]).ok()?))
        }),
        _ => None,
    };
    let db = store.lock().map_err(|_| Fault(UNKNOWN))?;
    finish(&db, key, &ticket, state, receipt.as_deref()).map_err(|_| Fault(UNKNOWN))?;
    Ok(state)
}

pub fn is_auto_reply(db: &Connection, source: &str) -> rusqlite::Result<bool> {
    if !db.table_exists(None, "teams_actions")? {
        return Ok(false);
    }
    db.query_row("SELECT EXISTS(SELECT 1 FROM teams_actions WHERE kind='auto' AND receipt=? AND state='sent')",
        [source],|r|r.get(0))
}
pub(super) fn candidate(db: &Connection, source: &str, d: &Draft) -> Action<Option<Value>> {
    let at = ms();
    let raw=db.query_row("SELECT c.item FROM teams_triage_candidates c
        JOIN teams_notification_members m ON m.message_id=c.id AND m.chat_id=c.chat AND m.digest=c.digest
        JOIN teams_notification_batches b ON b.id=m.batch_id AND b.scope=c.scope
        WHERE c.id=?1 AND c.scope=?2 AND c.created>?3-86400000 AND c.created<=?3
        AND b.status='pending' AND b.claim_epoch>0 AND b.next_at>?3
        AND NOT EXISTS(SELECT 1 FROM teams_triage_actions a WHERE a.message_id=c.id AND (a.state IN ('created','dismissed') OR a.until_at>?3))
        AND NOT EXISTS(SELECT 1 FROM teams_actions a WHERE a.kind='auto' AND (a.source=c.id OR (a.chat=c.chat AND a.origin=?4)))",
        params![source,d.scope,at,d.id],|r|r.get::<_,String>(0)).optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let v: Value = serde_json::from_str(&raw).map_err(|_| Fault(STALE))?;
    if v["id"] != source || !text(&v["chatLabel"]).starts_with("私聊「") {
        return Ok(None);
    }
    Ok(Some(v))
}

async fn automatic(app: &App, expected: &Value) -> Action<Option<String>> {
    let source = text(&expected["id"]);
    let _guard = SENDING.lock().await;
    let (d, item) = {
        let db = app.locked();
        if !db.table_exists(None, "teams_actions")? {
            return Ok(None);
        }
        let Some(d) = away::active(&db)? else {
            return Ok(None);
        };
        let Some(item) = candidate(&db, source, &d)? else {
            return Ok(None);
        };
        ensure(item == *expected, STALE)?;
        (d, item)
    };
    let chat = id(&item["chatId"])?;
    let mid = source
        .strip_prefix(&format!("{chat}:"))
        .ok_or(Fault(STALE))?;
    let label = text(&item["chatLabel"]);
    let (file, scope) = configured()?;
    ensure(scope == d.scope, STALE)?;
    let path = triage::ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &path,
    };
    let (cid, current) = find(&store, &file, name(label)).await?;
    ensure(cid == chat && current == label, STALE)?;
    let page = recent(&store, &file, chat).await?;
    ensure(
        page.as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == mid && m["direction"] == "in" && m["suggestion"] == item),
        STALE,
    )?;
    let state=post(&store,&file,&scope,chat,&d.body,|db,old|{
        ensure(away::active(db)?.as_ref()==Some(&d)&&candidate(db,source,&d)?.as_ref()==Some(&item),STALE)?;
        let stamp=allowed(db,old,chat,Some(mid))?;
        ensure(db.query_row("SELECT EXISTS(SELECT 1 FROM teams_triage_candidates WHERE id=? AND chat=? AND mid=? AND stamp=?)",
            params![source,chat,mid,stamp],|r|r.get::<_,bool>(0))?,STALE)?;
        db.execute("INSERT INTO teams_actions(kind,cid,origin,rev,scope,created,chat,label,body,source)
            VALUES('auto',?,?,?,?,?,?,?,?,?)",params![d.cid,d.id,d.rev,scope,ms(),chat,label,d.body,source])?;
        Ok(db.last_insert_rowid())
    }).await?;
    Ok(Some(
        match state {
            "sent" => "已按授权自动代回，仍需本人处理。",
            "rejected" => "Teams 明确拒绝了自动代回，此状态期间不会自动重试。",
            _ => UNKNOWN,
        }
        .into(),
    ))
}

pub async fn auto_reply(app: &App, item: &Value) -> Result<Option<String>, String> {
    automatic(app, item).await.map_err(|e| e.0.to_owned())
}
