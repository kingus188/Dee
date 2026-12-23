use super::*;

fn target(link: &str) -> Read<Url> {
    let url = Url::parse(link).map_err(|_| error(502, "邮件分页地址无效"))?;
    if url.scheme() != "https"
        || url.host_str() != Some("graph.microsoft.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !matches!(
            url.path().to_ascii_lowercase().as_str(),
            "/v1.0/me/mailfolders/inbox/messages/delta"
                | "/v1.0/me/mailfolders('inbox')/messages/delta"
        )
    {
        return Err(error(502, "邮件分页地址不受信任"));
    }
    Ok(url)
}

pub(super) fn summary(raw: &Value, old: &Value) -> Read<Value> {
    let from = &raw["from"]["emailAddress"];
    let limited = |v: &Value, k: &str, n| {
        v.as_str()
            .or_else(|| old[k].as_str())
            .unwrap_or(if k == "subject" {
                "（无主题）"
            } else {
                ""
            })
            .chars()
            .take(n)
            .collect::<String>()
    };
    let time = timestamp(raw.get("receivedDateTime").unwrap_or(&old["receivedAt"]))?
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let flag = |k: &str| {
        raw[k]
            .as_bool()
            .or_else(|| old[k].as_bool())
            .unwrap_or(false)
    };
    let mut item = json!({"id":id(&raw["id"])?,"receivedAt":time,"sender":limited(&from["name"],"sender",300),
        "address":limited(&from["address"],"address",320),"subject":limited(&raw["subject"],"subject",1000),
        "preview":limited(&raw["bodyPreview"],"preview",1000),"isRead":flag("isRead"),"hasAttachments":flag("hasAttachments")});
    if let Some(p) = [text(&raw["importance"]), text(&old["importance"])]
        .into_iter()
        .find(|p| matches!(*p, "low" | "normal" | "high"))
    {
        item["importance"] = json!(p);
    }
    Ok(item)
}

impl State {
    fn url(&self) -> Read<Url> {
        if let Some(link) = &self.cursor {
            return target(link);
        }
        let mut url = target(&format!("{GRAPH}/me/mailFolders/inbox/messages/delta"))?;
        url.query_pairs_mut()
            .append_pair(
                "$select",
                "id,subject,from,receivedDateTime,bodyPreview,body,isRead,hasAttachments,importance",
            )
            .append_pair("$top", "50")
            .append_pair(
                "$filter",
                &format!("receivedDateTime ge {}", self.initial_since),
            );
        Ok(url)
    }

    pub(super) fn page(&mut self, db: &Connection, data: &Value) -> Read<bool> {
        let items = rows(data)?;
        let next = data["@odata.nextLink"].as_str();
        let link = next
            .or_else(|| data["@odata.deltaLink"].as_str())
            .ok_or_else(|| error(502, "Outlook 未返回同步游标"))?;
        let cursor = target(link)?;
        let tx = db.unchecked_transaction().map_err(failure)?;
        let at = now();
        for raw in items {
            let key = id(&raw["id"])?;
            if raw.get("@removed").is_some() {
                tx.execute("DELETE FROM outlook_messages WHERE id=?", [key])
                    .map_err(failure)?;
            } else {
                let old = tx
                    .query_row(
                        "SELECT value,json_extract(value,'$.text') FROM outlook_messages WHERE id=?",
                        [key],
                        |r|Ok((store::message(r)?,r.get::<_,Option<String>>(1)?)),
                    )
                    .optional()
                    .map_err(failure)?;
                let mut item = summary(raw, old.as_ref().map(|v| &v.0).unwrap_or(&Value::Null))?;
                let message = match raw.get("body") {
                    Some(body) if text(&body["contentType"]).eq_ignore_ascii_case("text") => {
                        body["content"].as_str()
                    }
                    Some(_) => None,
                    None => old.as_ref().and_then(|v| v.1.as_deref()),
                }
                .unwrap_or_else(|| text(&item["preview"]));
                item["text"] = json!(message.chars().take(20000).collect::<String>());
                let sql = "INSERT INTO outlook_messages(id,received_at,value) VALUES(?,?,?) ON CONFLICT(id)
                    DO UPDATE SET received_at=excluded.received_at,value=excluded.value";
                tx.execute(
                    sql,
                    params![key, text(&item["receivedAt"]), item.to_string()],
                )
                .map_err(failure)?;
                if self.initial_complete && old.is_none() {
                    tx.execute(
                        "INSERT OR IGNORE INTO outlook_notices(message_id,created_at) VALUES(?,?)",
                        params![key, at],
                    )
                    .map_err(failure)?;
                }
                if item["isRead"] == false {
                    continue;
                }
            }
            let cancel = "UPDATE outlook_notices SET cancelled_at=? WHERE message_id=? AND cancelled_at IS NULL";
            tx.execute(cancel, params![at, key]).map_err(failure)?;
        }
        tx.execute(
            "DELETE FROM outlook_messages WHERE received_at<?",
            [store::days_ago(90)],
        )
        .map_err(failure)?;
        tx.execute(
            "DELETE FROM outlook_notices WHERE created_at<?",
            [store::days_ago(7)],
        )
        .map_err(failure)?;
        self.cursor = Some(cursor.into());
        if next.is_none() {
            self.initial_complete = true;
            self.last_success_at = Some(at);
            self.error.clear();
            self.next_sync = ms() + 60_000;
        }
        self.persist(&tx)?;
        tx.commit().map_err(failure)?;
        Ok(next.is_none())
    }

    pub(super) fn failed(&mut self, db: &Connection, status: u16, retry: &str) -> Read<()> {
        match status {
            410 => {
                self.reset(db, true)?;
                Err(error(409, "邮件增量游标已过期，将重新同步近 30 天邮件"))
            }
            429 | 503 => {
                let at = ms();
                let until = retry
                    .parse::<i64>()
                    .ok()
                    .map(|s| at.saturating_add(s.saturating_mul(1000)))
                    .or_else(|| {
                        chrono::DateTime::parse_from_rfc2822(retry)
                            .ok()
                            .map(|d| d.timestamp_millis())
                    })
                    .unwrap_or(0);
                self.retry_until = until.max(at + 60_000);
                Err(error(502, "Outlook 请求繁忙，正在按服务要求等待重试"))
            }
            401 => {
                if let Some(t) = self.tokens.as_mut() {
                    t.expires_at = 0
                }
                Err(error(502, "Outlook 访问令牌已失效，稍后自动重试"))
            }
            403 => Err(error(
                502,
                "Outlook 读取被拒绝，请检查 Mail.Read 委托权限和管理员授权",
            )),
            _ => Err(error(502, "Outlook 同步失败，稍后自动重试")),
        }
    }

    pub(super) async fn sync(
        &mut self,
        app: &App,
        client: &Client,
        source: Option<&Path>,
    ) -> Read<()> {
        for _ in 0..20 {
            let url = self.url()?;
            if self.tokens.as_ref().is_some_and(|t| t.expires_at <= ms()) {
                self.refresh_token(client).await?;
                self.persist(&app.locked())?;
            }
            let t = self
                .tokens
                .as_ref()
                .ok_or_else(|| error(409, "请先在设置中登录 Outlook"))?;
            let response = client
                .get(url)
                .bearer_auth(&t.access_token)
                .header(
                    "Prefer",
                    r#"IdType="ImmutableId", outlook.body-content-type="text""#,
                )
                .send()
                .await
                .map_err(|_| error(502, "Outlook 网络连接失败，稍后自动重试"))?;
            if !response.status().is_success() {
                let retry = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                return self.failed(&app.locked(), response.status().as_u16(), retry);
            }
            let data = response.json().await.map_err(|_| error(502, INVALID))?;
            if let Some(file) = source
                && self.account_key != Some(fingerprint(&account(file)?))
            {
                return Err(error(409, "账号配置已更改，请重新连接"));
            }
            if self.page(&app.locked(), &data)? {
                return Ok(());
            }
        }
        Err(error(
            503,
            "邮件较多，本轮已保存部分结果，将在下一轮继续同步",
        ))
    }
}
