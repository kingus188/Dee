//! Opt-in Teams self-chat. A durable claim precedes generation and a second one precedes POST.
use super::*;
use crate::config::{Catalog, Model, env_value};
use graph::{Graph, Transport};
use ledger::Ledger;

mod graph;
mod ledger;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const NOTES: &str = "48:notes";
const PREFIX: &str = "[Dee AI 测试回复] ";
const DAY: i64 = 86_400_000;

fn ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value))
}
fn owned(message: &Value, chat: &str, user: &str, mid: &str) -> bool {
    message["id"] == mid
        && message["chatId"] == chat
        && message["from"]["user"]["id"] == user
        && message["messageType"] == "message"
        && !messages::deleted(message)
}
fn verified(message: &Value, chat: &str, user: &str, mid: &str, digest: &str) -> bool {
    owned(message, chat, user, mid)
        && delivery::legacy_text(message).is_ok_and(|body| hash(&body) == digest)
}

pub(crate) struct Worker<T = Graph> {
    ledger: Ledger,
    graph: T,
    username: String,
    chat: String,
}

impl Worker {
    fn open(dir: &Path, username: String) -> Result<Self> {
        if username.trim().is_empty() {
            return Err("请指定 Teams 自聊账号".into());
        }
        let graph = Graph::new()?;
        Ok(Self {
            graph,
            ledger: Ledger::open(dir)?,
            username,
            chat: NOTES.into(),
        })
    }
}

async fn answer(model: &Model, input: String) -> Result<String> {
    let messages = [
        json!({"role":"system","content":"你是 Dee。请用简体中文简短回答本人在 Teams 自聊中的问题。没有工具权限，不声称执行任何外部操作。"}),
        json!({"role":"user","content":input}),
    ];
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        crate::runtime::codex::generate(
            &model.model,
            &model.base_url,
            &model.api_key,
            &messages,
            &[],
        ),
    )
    .await??;
    Ok(text(&result["text"]).to_owned())
}

impl<T: Transport> Worker<T> {
    async fn check_target(&mut self, user: &str) -> Result<()> {
        if self.chat != NOTES {
            self.graph.test_chat(user, &self.chat).await?;
        }
        Ok(())
    }

    async fn deliver<F: Future<Output = Result<String>>>(
        &mut self,
        generate: &impl Fn(String) -> F,
        user: &str,
        source: &Value,
        input: String,
        token: &str,
    ) -> Result<()> {
        let mid = text(&source["id"]);
        let at = timestamp(&source["createdDateTime"])
            .map_err(|_| INVALID)?
            .timestamp_millis();
        let raw = text(&source["body"]["content"]);
        if !(ms() - DAY..=ms() + 60_000).contains(&at)
            || raw.encode_utf16().count() > 8000
            || raw.to_ascii_lowercase().contains("<img")
            || source["attachments"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            return Err("自聊只接受一天内的短文本".into());
        }
        let answer = generate(input).await?;
        if answer.trim().is_empty() || answer.encode_utf16().count() > 1500 {
            return Err("自聊生成结果为空或过长".into());
        }
        let response = format!(
            "{PREFIX}{}",
            answer.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        let digest = hash(&response);
        self.graph.authenticate(true).await?;
        self.check_target(user).await?;
        let current = self.graph.message(&self.chat, mid).await?;
        if !owned(&current, &self.chat, user, mid)
            || current["body"] != source["body"]
            || current["attachments"] != source["attachments"]
        {
            return Err("Teams 自聊原文已变化".into());
        }
        self.ledger.sending(mid, token, &digest)?;
        let receipt = self.graph.post(&self.chat, &response).await?;
        if self.ledger.db.execute(
            "UPDATE replies SET reply_id=? WHERE source_id=? AND claim_token=? AND state='sending'",
            [&receipt, mid, token],
        )? != 1
        {
            return Err("无法保存发送回执".into());
        }
        let sent = self.graph.message(&self.chat, &receipt).await?;
        if !verified(&sent, &self.chat, user, &receipt, &digest) {
            return Err("发送回读不一致".into());
        }
        Ok(())
    }

    async fn reconcile(&mut self, user: &str) -> Result<()> {
        for (source, receipt, digest) in self.ledger.pending()? {
            let sent = self.graph.message(&self.chat, &receipt).await?;
            if verified(&sent, &self.chat, user, &receipt, &digest) {
                self.ledger.db.execute(
                    "UPDATE replies SET state='sent' WHERE state='unknown'
                    AND source_id=? AND reply_id=? AND reply_hash=?",
                    [source, receipt, digest],
                )?;
            }
        }
        Ok(())
    }

    async fn tick<F: Future<Output = Result<String>>>(
        &mut self,
        generate: impl Fn(String) -> F,
        limit: usize,
    ) -> Result<usize> {
        let user = self.graph.identity(&self.username).await?;
        let baseline = self.ledger.since(&user)?;
        self.check_target(&user).await?;
        let since = baseline.unwrap_or_else(ms);
        let mut messages = self
            .graph
            .messages(&self.chat, since.max(ms() - DAY))
            .await?;
        for m in &messages {
            id(&m["id"]).map_err(|_| INVALID)?;
            timestamp(&m["createdDateTime"]).map_err(|_| INVALID)?;
            if m["chatId"] != self.chat
                || (!m["from"]["user"].is_null() && m["from"]["user"]["id"] != user)
            {
                return Err("自聊消息与账号或目标不一致".into());
            }
        }
        if baseline.is_none() {
            self.ledger.baseline(&user, since, &messages)?;
            return Ok(0);
        }
        self.reconcile(&user).await?;
        for mid in self.ledger.retries()? {
            if messages.iter().any(|m| m["id"] == mid) {
                continue;
            }
            match self.graph.message(&self.chat, &mid).await {
                Ok(m)
                    if owned(&m, &self.chat, &user, &mid)
                        && timestamp(&m["createdDateTime"]).is_ok() =>
                {
                    messages.push(m)
                }
                Err(e) if !e.is::<graph::Missing>() => return Err(e),
                _ => {
                    self.ledger.db.execute(
                        "UPDATE replies SET state='failed' WHERE source_id=? AND state='retry'",
                        [mid],
                    )?;
                }
            }
        }
        messages.sort_by_key(|m| timestamp(&m["createdDateTime"]).ok());
        let mut count = 0;
        for m in messages {
            let mid = text(&m["id"]);
            let body = delivery::legacy_text(&m);
            if !owned(&m, &self.chat, &user, mid)
                || body
                    .as_ref()
                    .is_ok_and(|text| text.is_empty() || text.starts_with(PREFIX.trim_end()))
                || timestamp(&m["createdDateTime"])
                    .map_err(|_| INVALID)?
                    .timestamp_millis()
                    < since
            {
                self.ledger.db.execute(
                    "UPDATE replies SET state='failed' WHERE source_id=? AND state='retry'",
                    [mid],
                )?;
                continue;
            }
            let Some(token) = self.ledger.claim(mid)? else {
                continue;
            };
            let result = match body {
                Ok(input) => self.deliver(&generate, &user, &m, input, &token).await,
                Err(_) => Err(INVALID.into()),
            };
            self.ledger.finish(mid, &token, result.is_ok())?;
            result?;
            count += 1;
            if count >= limit {
                break;
            }
        }
        Ok(count)
    }
}

impl Worker {
    pub(crate) async fn run(mut self, model: &Model) {
        let mut failures = 0;
        loop {
            self.graph.retry_ms = 0;
            match self.tick(|input| answer(model, input), usize::MAX).await {
                Ok(_) => failures = 0,
                Err(_) => {
                    failures = (failures + 1).min(6);
                    if failures == 1 {
                        eprintln!("Teams 自聊未完成，请核对账号、模型与发送回执");
                    }
                }
            }
            let delay = (5000u64 << failures).min(300_000).max(self.graph.retry_ms);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }
}

pub(crate) fn configured(dir: &Path, models: &Catalog) -> Result<Option<Worker>> {
    if env_value("TEAMS_SELF_CHAT_ENABLED") != "1" || env_value("PI_OFFLINE") == "1" {
        return Ok(None);
    }
    models.model().ok_or("请先配置 Teams 自聊模型")?;
    Ok(Some(Worker::open(
        dir,
        env_value("TEAMS_SELF_CHAT_USERNAME"),
    )?))
}

async fn probe(model: &Model, username: String, seed: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut worker = Worker::open(temp.path(), username)?;
    let user = worker.graph.identity(&worker.username).await?;
    worker.chat = worker
        .graph
        .test_chat(&user, &env_value("TEAMS_SELF_CHAT_ID"))
        .await?;
    worker.tick(|input| answer(model, input), 1).await?;
    if seed {
        worker.graph.authenticate(true).await?;
        worker.check_target(&user).await?;
        let chat = &worker.chat;
        worker
            .graph
            .post(chat, "你好 Dee，请用一句话说明你能怎样帮助我整理工作消息。")
            .await?;
    }
    let max = if seed { 1 } else { 3 };
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut replies = 0;
    while Instant::now() < deadline && replies < max {
        replies += worker
            .tick(|input| answer(model, input), max - replies)
            .await?;
        if replies < max {
            tokio::time::sleep(Duration::from_secs(3)).await
        }
    }
    if replies == 0 {
        return Err("测试窗口内没有完成回复".into());
    }
    println!("{}", json!({"state":"verified","replies":replies}));
    Ok(())
}

pub(crate) async fn cli(command: &str, args: &[String]) -> Result<()> {
    if command == "--teams-self-chat-recovery" {
        println!("{}", serde_json::to_string_pretty(&ledger::recover(args)?)?);
        return Ok(());
    }
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL)")?;
    let catalog = Catalog::load(&db)?;
    let model = catalog.model().ok_or("请配置自聊模型")?;
    match (command, args) {
        ("--teams-self-chat-service", [username]) => {
            let dir = env_value("TEAMS_SELF_CHAT_STATE_DIR");
            if dir.is_empty() {
                return Err("请设置 TEAMS_SELF_CHAT_STATE_DIR".into());
            }
            Worker::open(Path::new(&dir), username.clone())?
                .run(model)
                .await;
        }
        ("--teams-self-chat-test", [username, rest @ ..])
            if rest.is_empty() || rest == ["--seed"] =>
        {
            tokio::time::timeout(
                Duration::from_secs(150),
                probe(model, username.clone(), !rest.is_empty()),
            )
            .await??;
        }
        _ => return Err("请指定自聊账号和正确的命令参数".into()),
    }
    Ok(())
}
