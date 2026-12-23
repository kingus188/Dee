use crate::{
    Result,
    api::Bot,
    ilink::{self, Failure},
    state::{atomic, fingerprint},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::sleep;

#[derive(Deserialize)]
struct Updates {
    #[serde(default)]
    msgs: Option<Vec<Message>>,
    get_updates_buf: Option<String>,
    longpolling_timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Message {
    message_id: Value,
    from_user_id: String,
    to_user_id: Option<String>,
    create_time_ms: Option<i64>,
    context_token: Option<String>,
    item_list: Option<Vec<Value>>,
}

fn quote(reference: &Value) -> String {
    let title = reference["title"].as_str().unwrap_or_default().trim();
    let item = &reference["message_item"];
    let body = match item["type"].as_u64() {
        Some(1) => item["text_item"]["text"]
            .as_str()
            .unwrap_or_default()
            .trim(),
        Some(2) => "[图片]",
        Some(3) => item["voice_item"]["text"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("[语音]"),
        Some(4) => "[文件]",
        Some(5) => "[视频]",
        _ => "",
    };
    let value = match (title, body) {
        ("", _) => body.to_owned(),
        _ if body.is_empty() || body == title => title.to_owned(),
        _ => format!("{title} | {body}"),
    };
    if let Some((end, _)) = value.char_indices().nth(500) {
        return format!("{}…", &value[..end]);
    }
    value
}

impl Message {
    fn payload(&self, bot: &Bot, id: &str, has_token: bool) -> Value {
        let mut text = Vec::new();
        let mut voice = "";
        let mut media = Vec::new();
        let mut quoted = String::new();
        for item in self.item_list.iter().flatten() {
            match item["type"].as_u64() {
                Some(1) => {
                    if let Some(s) = item["text_item"]["text"].as_str().filter(|v| !v.is_empty()) {
                        text.push(s);
                        // Third-party quoted text must never become the user's authorization.
                        if quoted.is_empty() {
                            quoted = quote(&item["ref_msg"]);
                        }
                    }
                }
                Some(2) => media.push(json!({"type":"image"})),
                Some(3) => match item["voice_item"]["text"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                {
                    Some(v) => voice = v,
                    None => media.push(json!({"type":"voice"})),
                },
                Some(4) => media.push(json!({"type":"file"})),
                Some(5) => media.push(json!({"type":"video"})),
                _ => (),
            }
        }
        let ms = self.create_time_ms.unwrap_or_default();
        let mut body = json!({"binding":bot.name,"from_wxid":self.from_user_id,"message_id":id,
            "to_bot_id":bot.session.ilink_bot_id,"create_time":if ms/1000==0 {ms}else{ms/1000},
            "text":text.join("\n"), "media":media, "has_context_token":has_token});
        if !voice.is_empty() {
            body["voice_text"] = json!(voice);
        }
        if !quoted.is_empty() {
            body["quote"] = json!(quoted);
        }
        body
    }

    async fn forward(self, bot: &Bot) -> Result<()> {
        let sender = &self.from_user_id;
        if !bot.allow.contains(sender) {
            return Ok(());
        }
        if self
            .to_user_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && id != bot.session.ilink_bot_id)
        {
            return Err("wrong inbound bot id");
        }
        let id = match self.message_id.as_str() {
            Some(s) => s.to_owned(),
            None => self
                .message_id
                .as_u64()
                .ok_or("invalid message id")?
                .to_string(),
        };
        if !(1..=32).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid message id");
        }
        let receipt = fingerprint(&[sender, &id]);
        if bot
            .store
            .receipts()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM received WHERE id=?)",
                [&receipt],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|_| "cannot check inbound receipt")?
        {
            return Ok(());
        }
        let token = bot.store.context(sender, self.context_token.as_deref())?;
        let body = self.payload(bot, &id, token.is_some());
        let response = bot
            .http
            .post(&bot.webhook)
            .bearer_auth(&bot.key)
            .json(&body)
            .send()
            .await
            .map_err(|_| "webhook unavailable")?;
        if !response.status().is_success() {
            return Err("webhook rejected message");
        }
        bot.store
            .receipts()?
            .execute("INSERT INTO received VALUES(?)", [receipt])
            .map_err(|_| "cannot save inbound receipt")?;
        Ok(())
    }
}

pub async fn batch(bot: &Bot, timeout: &mut Duration) -> Result<()> {
    let cursor = bot.store.cursor()?;
    let request = bot
        .session
        .post(&bot.http, "getupdates", json!({"get_updates_buf":cursor}))
        .timeout(*timeout + Duration::from_secs(10));
    let response = match ilink::request(request).await {
        Ok(response) => response,
        Err(Failure::Expired) => {
            bot.expire()?;
            return Err("session expired (-14), login required");
        }
        Err(_) => return Err("getupdates failed"),
    };
    let updates: Updates =
        serde_json::from_value(response).map_err(|_| "invalid getupdates response")?;
    if let Some(ms) = updates.longpolling_timeout_ms.filter(|ms| *ms > 0) {
        *timeout = Duration::from_millis(ms.min(300_000));
    }
    for message in updates.msgs.into_iter().flatten() {
        if bot.expired() {
            return Err("session expired");
        }
        message.forward(bot).await?;
    }
    if let Some(next) = updates
        .get_updates_buf
        .filter(|s| !s.is_empty() && *s != cursor)
    {
        atomic(&bot.store.path.join("cursor"), next.as_bytes())?;
    }
    Ok(())
}

pub async fn poll(bot: Arc<Bot>) {
    let mut timeout = Duration::from_secs(35);
    let mut failures = 0u32;
    while !bot.expired() {
        match batch(&bot, &mut timeout).await {
            Ok(()) => {
                failures = 0;
                sleep(Duration::from_millis(100)).await;
            }
            Err(reason) => {
                eprintln!("{}: {reason}", bot.name);
                if bot.expired() {
                    break;
                }
                failures = failures.saturating_add(1);
                sleep(Duration::from_secs(if failures >= 3 { 30 } else { 2 })).await;
            }
        }
    }
}
