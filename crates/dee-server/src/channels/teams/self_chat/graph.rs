use super::*;

pub(crate) struct Graph {
    client: Client,
    read: Session,
    send: Session,
    file: PathBuf,
    account: Value,
    pub retry_ms: u64,
}

impl Graph {
    pub fn new() -> Result<Self> {
        let file = triage::source().ok_or("请设置 TEAMS_CONFIG_DIR 并确认在线模式")?;
        let account = account(&file).map_err(|_| "Teams 委托账号未配置")?;
        let client = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            read: Session::default(),
            send: Session::default(),
            file,
            account,
            retry_ms: 0,
        })
    }
}

impl Transport for Graph {
    async fn authenticate(&mut self, sending: bool) -> Result<()> {
        if account(&self.file).map_err(|_| "无法核对 Teams 账号")? != self.account {
            return Err("Teams 账号已更改，请重启服务".into());
        }
        let (session, scope) = if sending {
            (&mut self.send, "ChatMessage.Send")
        } else {
            (&mut self.read, "Chat.Read")
        };
        session
            .authenticate(&self.client, &self.account, scope)
            .await
            .map_err(|_| "Teams 登录失败")?;
        Ok(())
    }

    async fn request(&mut self, url: Url, body: Option<Value>) -> Result<Value> {
        let (request, session) = match body {
            Some(value) => (self.client.post(url).json(&value), &mut self.send),
            None => (self.client.get(url), &mut self.read),
        };
        let response = request
            .bearer_auth(&session.access)
            .send()
            .await
            .map_err(|_| "Teams 请求失败")?;
        let code = response.status().as_u16();
        match code {
            200 | 201 => Ok(response.json().await.map_err(|_| "Teams 返回格式无效")?),
            401 => {
                session.expires = None;
                Err(DENIED.into())
            }
            403 | 404 => Err(Box::new(Missing)),
            429 | 503 => {
                self.retry_ms = retry_ms(
                    response
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok()),
                    ms(),
                ) as u64;
                Err("Teams 服务暂不可用".into())
            }
            _ => Err("Teams 请求未完成".into()),
        }
    }
}

pub(crate) trait Transport {
    async fn authenticate(&mut self, sending: bool) -> Result<()>;
    async fn request(&mut self, url: Url, body: Option<Value>) -> Result<Value>;

    async fn identity(&mut self, username: &str) -> Result<String> {
        self.authenticate(false).await?;
        let me = self
            .request(Url::parse(&format!("{GRAPH}/me"))?, None)
            .await?;
        let login = text(&me["userPrincipalName"])
            .split('@')
            .next()
            .unwrap_or_default();
        if username.trim().is_empty() || !login.eq_ignore_ascii_case(username) {
            return Err("当前 Teams 账号与指定账号不一致".into());
        }
        Ok(id(&me["id"]).map_err(|_| INVALID)?.to_owned())
    }

    async fn post(&mut self, chat: &str, content: &str) -> Result<String> {
        let response = self
            .request(
                messages::chat_url(chat).map_err(|_| INVALID)?,
                Some(json!({"body":{"contentType":"text","content":content}})),
            )
            .await?;
        Ok(id(&response["id"]).map_err(|_| "发送缺少回执")?.to_owned())
    }

    async fn message(&mut self, chat: &str, mid: &str) -> Result<Value> {
        if mid.is_empty() || matches!(mid, "." | "..") || mid.contains(['/', '\\', '%']) {
            return Err(INVALID.into());
        }
        let mut url = messages::chat_url(chat).map_err(|_| INVALID)?;
        url.path_segments_mut().map_err(|_| INVALID)?.push(mid);
        self.request(url, None).await
    }

    async fn pages(&mut self, base: Url, since: Option<i64>) -> Result<Vec<Value>> {
        let mut seen = std::collections::HashSet::new();
        let mut url = base.clone();
        let mut output = Vec::new();
        loop {
            if seen.len() >= 100 || !seen.insert(url.clone()) {
                return Err("Teams 分页未完成".into());
            }
            let page = self.request(url, None).await?;
            let records = rows(&page).map_err(|_| INVALID)?;
            let end = since.is_some_and(|limit| {
                records.iter().any(|m| {
                    timestamp(&m["createdDateTime"]).is_ok_and(|t| t.timestamp_millis() < limit)
                })
            });
            output.extend_from_slice(records);
            if end || page["@odata.nextLink"].is_null() {
                break;
            }
            url = messages::cursor(&base, text(&page["@odata.nextLink"]), 502)
                .map_err(|_| INVALID)?;
        }
        Ok(output)
    }

    async fn messages(&mut self, chat: &str, since: i64) -> Result<Vec<Value>> {
        let mut url = messages::chat_url(chat).map_err(|_| INVALID)?;
        url.set_query(Some("$top=50&$orderby=createdDateTime%20desc"));
        self.pages(url, Some(since)).await
    }

    async fn test_chat(&mut self, user: &str, target: &str) -> Result<String> {
        if target == NOTES {
            return Ok(target.to_owned());
        }
        let chats = self
            .pages(
                Url::parse(&format!("{GRAPH}/me/chats?$expand=members&$top=50"))?,
                None,
            )
            .await?;
        let mut matches = chats.iter().filter(|chat| {
            (target.is_empty() || chat["id"] == target)
                && chat["chatType"] == "oneOnOne"
                && chat["members"]
                    .as_array()
                    .is_some_and(|members| members.len() == 1 && members[0]["userId"] == user)
        });
        let chat = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or("无法唯一确认与自己聊天")?;
        Ok(id(&chat["id"]).map_err(|_| INVALID)?.to_owned())
    }
}

#[derive(Debug)]
pub(super) struct Missing;
impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Teams 消息不存在或无权访问")
    }
}
impl std::error::Error for Missing {}
