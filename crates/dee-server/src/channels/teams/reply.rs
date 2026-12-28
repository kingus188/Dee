use super::*;
use crate::api::reply::failure;

// The direct reply form submits exactly one human-authored message. No model tool calls this.
pub(super) fn enabled() -> bool {
    env::var("PI_OFFLINE").as_deref() != Ok("1")
        && env::var("AUTH_DISABLED").as_deref() != Ok("1")
        && env::var("DEMO_PASSWORD").is_ok_and(|s| !s.is_empty())
}

struct ReplyRequest<'a> {
    request: &'a str,
    chat: &'a str,
    content: &'a str,
    fingerprint: String,
    url: Url,
}

impl<'a> ReplyRequest<'a> {
    fn parse(body: &'a Value) -> Read<Self> {
        let chat = text(&body["chatId"]);
        let url = messages::chat_url(chat)?;
        let request = text(&body["requestId"]);
        if request.len() != 36 || !request.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(error(400, "发送请求编号无效"));
        }
        let content = text(&body["text"]);
        if content.trim().is_empty() || content.len() > 16000 {
            return Err(error(400, "回复不能为空，且不能超过 16000 UTF-8 字节"));
        }
        if body.as_object().is_none_or(|o| o.len() != 3) {
            return Err(error(400, "请通过 Teams 回复框确认本次发送"));
        }
        let fingerprint = format!("{:x}", Sha256::digest(json!([chat, content]).to_string()));
        Ok(Self {
            request,
            chat,
            content,
            fingerprint,
            url,
        })
    }

    fn result(&self, state: &str) -> Read<Value> {
        let mut out = json!({"requestId":self.request,"chatId":self.chat,"state":state});
        match state {
            "rejected" => {
                out["error"] =
                    json!("Teams 未接受发送，请检查登录状态及 ChatMessage.Send 权限后重试。")
            }
            "unknown" => out["error"] = json!("发送结果未确认，请先在 Teams 核对，勿重复发送。"),
            "sent" | "sending" => {}
            _ => return Err(error(503, "无法核对发送回执，请先在 Teams 核对")),
        }
        Ok(out)
    }

    fn lookup(&self, db: &Connection) -> Read<Option<Value>> {
        let record = db.query_row("SELECT chat_id,fingerprint,state FROM teams_direct_replies WHERE request_id=? COLLATE NOCASE",
            [self.request],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?)))
            .optional().map_err(failure)?;
        if let Some((chat, hash, state)) = record {
            if chat != self.chat || hash != self.fingerprint {
                return Err(error(409, "发送请求编号已用于另一份回复，请重新编辑后发送"));
            }
            return self
                .result(if state == "sending" {
                    "unknown"
                } else {
                    &state
                })
                .map(Some);
        }
        // A new UUID cannot establish whether an earlier identical message arrived.
        if db.query_row("SELECT EXISTS(SELECT 1 FROM teams_direct_replies WHERE fingerprint=? AND state IN ('sending','unknown'))",
            [&self.fingerprint],|r|r.get::<_,bool>(0)).map_err(failure)? {
            return self.result("unknown").map(Some);
        }
        Ok(None)
    }

    fn replay(&self, store: &Store<'_>) -> Read<Option<Value>> {
        if let Some(data) = self.lookup(&*store.lock()?)? {
            return Ok(Some(data));
        }
        if let Some(old) = legacy(store.legacy)?
            && has_table(&old, "teams_direct_replies")?
        {
            return self.lookup(&old);
        }
        Ok(None)
    }

    fn check(&self, store: &Store<'_>) -> Read<[i64; 4]> {
        let local = store.lock()?;
        let ledger = legacy(store.legacy)?;
        let old = ledger.as_ref();
        if !messages::permitted(Some(&local), self.chat, None)?
            || !messages::permitted(old, self.chat, None)?
        {
            return Err(error(403, DENIED));
        }
        access::stamp(&local, old, self.chat)
    }

    fn message(&self) -> Value {
        json!({"body":{"contentType":"text","content":self.content}})
    }

    async fn once<F: Future<Output = Option<u16>>>(
        &self,
        store: &Store<'_>,
        authorize: impl Future<Output = Option<String>>,
        post: impl FnOnce(String) -> F,
    ) -> Read<Value> {
        let stamp = self.check(store)?;
        // Commit before the first possible POST. Cancellation, a crash or a failed receipt write
        // leaves an unknown outcome that is never eligible for a retry.
        {
            let db = store.lock()?;
            let tx = db.unchecked_transaction().map_err(failure)?;
            if let Some(data) = self.lookup(&tx)? {
                return Ok(data);
            }
            tx.execute(
                "INSERT INTO teams_direct_replies(request_id,chat_id,fingerprint,state)
                VALUES(?,?,?,'unknown')",
                [self.request, self.chat, &self.fingerprint],
            )
            .map_err(failure)?;
            tx.commit().map_err(failure)?;
        }
        let state = if let Some(token) = authorize.await {
            let _reader = TEAMS.lock().await;
            if self.check(store) == Ok(stamp) {
                outcome(post(token).await)
            } else {
                "rejected"
            }
        } else {
            "rejected"
        };
        if store
            .lock()?
            .execute(
                "UPDATE teams_direct_replies SET state=? WHERE request_id=? AND state='unknown'",
                [state, self.request],
            )
            .map_err(failure)?
            != 1
        {
            return self.result("unknown");
        }
        self.result(state)
    }
}

fn outcome(status: Option<u16>) -> &'static str {
    match status {
        Some(200..=299) => "sent",
        Some(400..=407 | 409..=499) => "rejected",
        _ => "unknown",
    }
}

static SEND: Mutex<Option<Session>> = Mutex::const_new(None);

pub(super) async fn submit(
    store: &Store<'_>,
    body: &Value,
    offline: bool,
    source: Option<&Path>,
) -> Read<Value> {
    let req = ReplyRequest::parse(body)?;
    store.init()?;
    let mut guard = SEND.lock().await;
    if let Some(data) = req.replay(store)? {
        return Ok(data);
    }
    let Some(file) = source.filter(|_| !offline) else {
        return Err(error(503, "Teams 发送尚未连接，请检查账号配置"));
    };
    if !enabled() {
        return Err(error(403, "启用服务端登录保护后才能回复 Teams"));
    }
    let a = account(file)?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("chatId", req.chat)
        .finish();
    read(
        "/api/teams/conversations/messages",
        &query,
        false,
        Some(file),
        store,
    )
    .await?;
    if account(file)? != a {
        return Err(error(409, "账号配置已更改，请重新读取"));
    }
    let identity = Sha256::digest(a.to_string()).into();
    let sender = guard.get_or_insert_with(Session::default);
    if sender.identity != identity {
        *sender = Session {
            identity,
            ..Session::default()
        };
    }
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| error(503, "Teams 连接初始化失败"))?;
    let result = req
        .once(
            store,
            async {
                sender
                    .authenticate(&client, &a, "ChatMessage.Send")
                    .await
                    .ok()?;
                Some(sender.access.clone())
            },
            |token| async {
                if !enabled() || account(file).as_ref() != Ok(&a) {
                    return Some(403);
                }
                client
                    .post(req.url.clone())
                    .bearer_auth(token)
                    .json(&req.message())
                    .send()
                    .await
                    .ok()
                    .map(|r| r.status().as_u16())
            },
        )
        .await;
    if result.as_ref().is_ok_and(|v| v["state"] == "rejected") {
        sender.access.clear();
        sender.expires = None;
    }
    result
}

#[cfg(test)]
mod tests;
