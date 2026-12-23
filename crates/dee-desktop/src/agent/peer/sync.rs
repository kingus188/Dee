use super::*;

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS sharing(
        node TEXT, first_message TEXT, public_id TEXT NOT NULL UNIQUE, mode TEXT DEFAULT 'local',
        summary TEXT DEFAULT '',revision INTEGER DEFAULT 0,sent INTEGER DEFAULT 0,
        entries INTEGER DEFAULT 0,attempts INTEGER DEFAULT 0, PRIMARY KEY(node,first_message))",
    )
    .map_err(|_| STORAGE)
}

impl Peer {
    // A private, server-specific address keeps native thread IDs and paths off the wire.
    pub(super) fn scope(&self, agent: &Shared, input: Option<&Value>) -> Result<Value> {
        let agent = agent.lock().unwrap();
        let active = agent.store.active();
        let Some((key, _)) = active.messages.first() else {
            return if input.is_some() {
                Err(EXPIRED)
            } else {
                Ok(Value::Null)
            };
        };
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO sharing(node,first_message,public_id) VALUES(?,?,?)",
            params![self.node, key, Uuid::new_v4().to_string()],
        )
        .map_err(|_| STORAGE)?;
        if let Some(v) = input {
            let mode = text(&v["mode"]);
            if mode == "summary"
                && let Some(rev) = v.get("sourceRevision")
                && rev != &draft::revision(active)
            {
                return Err("会话已变化，请重新生成摘要再发布");
            }
            let summary = if mode == "summary" {
                text(&v["summary"])
            } else {
                ""
            };
            if !matches!(mode, "full" | "summary" | "local")
                || (mode == "summary" && summary.trim().is_empty())
                || summary.encode_utf16().count() > 32000
            {
                return Err(INVALID);
            }
            let changed=db.execute("UPDATE sharing SET mode=?,summary=?,entries=?,revision=revision+1,attempts=0 WHERE node=? AND first_message=? AND public_id=?",
                params![mode,summary,active.messages.len(),self.node,key,text(&v["sessionId"])]).map_err(|_|STORAGE)?;
            if changed != 1 {
                return Err(EXPIRED);
            }
        }
        db.query_row("SELECT public_id,mode,summary,revision,sent,entries,attempts FROM sharing WHERE node=? AND first_message=?",params![self.node,key],|r|{
            let mode=r.get::<_,String>(1)?;
            let rev=r.get::<_,i64>(3)?;
            let sent=r.get::<_,i64>(4)?;
            let pending=rev!=sent || (mode=="full" && r.get::<_,usize>(5)?!=active.messages.len());
            Ok(json!({"sessionId":r.get::<_,String>(0)?,"mode":mode,"summary":r.get::<_,String>(2)?,
                "revision":rev,"sentRevision":sent,"previouslyShared":sent>0 || r.get::<_,i64>(6)?>0,
                "status":if mode=="local"{"local"}else if pending{"pending"}else{"synced"}}))
        }).map_err(|_|STORAGE)
    }

    pub(super) fn pending(&self, agent: &Shared) -> Result<Option<Value>> {
        let agent = agent.lock().unwrap();
        let db = self.db.lock().unwrap();
        let mut stmt=db.prepare("SELECT first_message,public_id,mode,summary,revision,sent,entries,attempts FROM sharing WHERE node=? AND mode!='local' ORDER BY attempts").map_err(|_|STORAGE)?;
        let rows = stmt
            .query_map([&self.node], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, usize>(6)?,
                    r.get::<_, u32>(7)?,
                ))
            })
            .map_err(|_| STORAGE)?;
        let mut exhausted = false;
        for row in rows {
            let (first, id, mode, summary, mut rev, sent, len, n) = row.map_err(|_| STORAGE)?;
            let Some(session) = agent
                .store
                .sessions()
                .iter()
                .find(|s| s.messages.first().is_some_and(|(k, _)| k == &first))
            else {
                continue;
            };
            let changed = mode == "full" && len != session.messages.len();
            if !changed && rev == sent {
                continue;
            }
            if !changed && n >= 5 {
                exhausted = true;
                continue;
            }
            if changed {
                rev += 1
            }
            let messages = if mode == "summary" {
                json!([{"id":"shared-summary","role":"assistant","text":format!("User-shared summary and results:\n{summary}")}])
            } else {
                Value::Array(session.messages.iter().enumerate().map(|(i,(key,msg))|json!({
                    "role":if key.starts_with("user:"){"user"}else{"assistant"},"id":i.to_string(),"text":msg
                })).collect())
            };
            db.execute(
                "UPDATE sharing SET revision=?,entries=?,attempts=? WHERE public_id=?",
                params![
                    rev,
                    session.messages.len(),
                    if changed { 1 } else { n + 1 },
                    id
                ],
            )
            .map_err(|_| STORAGE)?;
            return Ok(Some(
                json!({"deviceId":self.node,"agent":session.agent,"sessionId":id,"revision":rev,"messages":messages}),
            ));
        }
        if exhausted {
            return Err("同步多次未确认，请检查服务端并重新选择共享范围");
        }
        Ok(None)
    }

    fn shared_sessions(&self, agent: &Shared) -> Result<Value> {
        let a = agent.lock().unwrap();
        let db = self.db.lock().unwrap();
        let mut stmt=db.prepare("SELECT public_id, first_message FROM sharing WHERE node=? AND mode!='local' AND sent>0 ORDER BY rowid DESC LIMIT 500").map_err(|_|STORAGE)?;
        let mut items = vec![];
        let mut rows = stmt.query([&self.node]).map_err(|_| STORAGE)?;
        while let Some(row) = rows.next().map_err(|_| STORAGE)? {
            let first: String = row.get(1).map_err(|_| STORAGE)?;
            let id: String = row.get(0).map_err(|_| STORAGE)?;
            if let Some(s) = a
                .store
                .sessions()
                .iter()
                .find(|s| s.messages.first().is_some_and(|(k, _)| k == &first))
            {
                items.push(json!({"agent":s.agent,"sessionId":id,"status":s.status}));
            }
        }
        Ok(Value::Array(items))
    }
    pub(super) async fn upload(&self, agent: &Shared) -> Result<()> {
        let _lease = self.uploading.lock().await;
        let items = self.shared_sessions(agent)?;
        if self.catalog.lock().unwrap().as_ref() != Some(&items) {
            let response = self
                .request(
                    "sessions",
                    Some(&json!({"deviceId":self.node,"items":items})),
                )
                .await?;
            if response["count"] != items.as_array().ok_or(INVALID)?.len() {
                return Err(EXPIRED);
            }
            *self.catalog.lock().unwrap() = Some(items);
        }
        let Some(body) = self.pending(agent)? else {
            return Ok(());
        };
        let response = self.request("conversations", Some(&body)).await?;
        if response["revision"] != body["revision"] || !response["id"].is_i64() {
            return Err(EXPIRED);
        }
        let removed = response["removed"] == true;
        self.db.lock().unwrap().execute("UPDATE sharing SET sent=?,attempts=0,mode=CASE WHEN ? THEN 'local' ELSE mode END WHERE public_id=? AND revision=?",
            params![body["revision"].as_i64(),removed,text(&body["sessionId"]),body["revision"].as_i64()]).map_err(|_|STORAGE)?;
        if removed {
            return Err("服务器历史已移除，已停止同步");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_by_default_summary_is_fixed_and_full_uses_new_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let a = super::super::super::tests::fixture(dir.path());
        let p = Peer::open(
            dir.path(),
            Url::parse("https://example.org").unwrap(),
            String::new(),
        )
        .unwrap();
        a.lock()
            .unwrap()
            .store
            .begin("first", "private text")
            .unwrap();
        let state = p.scope(&a, None).unwrap();
        assert_eq!(state["mode"], "local");
        assert!(p.pending(&a).unwrap().is_none());
        let set = |mode| {
            p.scope(&a,Some(&json!({"sessionId":state["sessionId"],"mode":mode,"summary":"approved summary"}))).unwrap()
        };
        set("summary");
        let summary = p.pending(&a).unwrap().unwrap();
        assert!(!summary.to_string().contains("private"));
        assert!(summary.to_string().contains("approved summary"));
        a.lock().unwrap().store.begin("next", "extra text").unwrap();
        assert_eq!(p.pending(&a).unwrap().unwrap(), summary);
        set("full");
        let full = p.pending(&a).unwrap().unwrap();
        assert_eq!(full["messages"][1]["text"], "extra text");
        assert_eq!(full["revision"], 2);
        assert!(!full.to_string().contains("workspace"));
        a.lock().unwrap().store.begin("third", "future").unwrap();
        assert_eq!(p.pending(&a).unwrap().unwrap()["revision"], 3);
        set("local");
        assert!(p.pending(&a).unwrap().is_none());
        let other = Peer::open(
            dir.path(),
            Url::parse("https://example.net").unwrap(),
            String::new(),
        )
        .unwrap();
        assert_ne!(
            other.scope(&a, None).unwrap()["sessionId"],
            state["sessionId"]
        );
        assert!(
            other
                .scope(
                    &a,
                    Some(&json!({"sessionId":state["sessionId"],"mode":"full"}))
                )
                .is_err()
        );
    }
}
