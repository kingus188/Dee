use crate::{
    Result,
    api::Bot,
    ilink::{self, Failure},
    state::{atomic, fingerprint},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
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
    // A local grant is outside the HTTP API. A webhook key alone cannot authorize a Mac task.
    fn grant_owner_turn(
        &self,
        binding: &str,
        login_id: &str,
        body: &[u8],
        root: Option<PathBuf>,
    ) -> Result<Option<PathBuf>> {
        let Some(root) = root else {
            return Ok(None);
        };
        let Some([item]) = self.item_list.as_deref() else {
            return Ok(None);
        };
        let text = match item["type"].as_u64() {
            Some(1) => &item["text_item"]["text"],
            Some(3) => &item["voice_item"]["text"],
            _ => return Ok(None),
        };
        let owner = format!("{:x}", Sha256::digest(self.from_user_id.as_bytes()));
        if binding != "primary"
            || self.from_user_id != login_id
            || !root.is_absolute()
            || root.is_symlink()
            || root.file_name().and_then(|s| s.to_str()) != Some(owner.as_str())
            || !item["ref_msg"].is_null()
            || text.as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Ok(None);
        }
        let path = root.join(format!("{:x}", Sha256::digest(body)));
        atomic(&path, b"")?;
        Ok(Some(path))
    }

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
        let body = serde_json::to_vec(&self.payload(bot, &id, token.is_some()))
            .map_err(|_| "cannot encode webhook")?;
        let root = std::env::var_os("DEE_WECHAT_OWNER_DIR").map(PathBuf::from);
        let grant = self.grant_owner_turn(&bot.name, &bot.session.ilink_user_id, &body, root)?;
        let response = bot
            .http
            .post(&bot.webhook)
            .bearer_auth(&bot.key)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await;
        if let Some(path) = grant {
            std::fs::remove_file(path).map_err(|_| "cannot clear local grant")?;
        }
        let response = response.map_err(|_| "webhook unavailable")?;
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

#[test]
fn quotes_keep_the_original_bridge_format_and_unicode_limit() {
    let text = json!({"type":1,"text_item":{"text":" 好的 "}});
    for (reference, expected) in [
        (Value::Null, ""),
        (json!({}), ""),
        (json!({"title":" 目标聊天 "}), "目标聊天"),
        (json!({"message_item":text}), "好的"),
        (json!({"title":"摘要","message_item":text}), "摘要 | 好的"),
        (json!({"title":"好的","message_item":text}), "好的"),
        (json!({"message_item":{"type":2}}), "[图片]"),
        (json!({"message_item":{"type":3}}), "[语音]"),
        (
            json!({"message_item":{"type":3,"voice_item":{"text":" 转写 "}}}),
            "转写",
        ),
        (json!({"message_item":{"type":4}}), "[文件]"),
        (json!({"message_item":{"type":5}}), "[视频]"),
    ] {
        assert_eq!(quote(&reference), expected);
    }
    let limit = "😀".repeat(500);
    assert_eq!(quote(&json!({"title":limit})), limit);
    assert_eq!(quote(&json!({"title":"😀".repeat(501)})), limit + "…");
}

#[test]
fn local_grant_requires_the_pinned_login_and_direct_content() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(format!("{:x}", Sha256::digest(b"owner")));
    std::fs::create_dir(&root).unwrap();
    let grant = |sender: &str, login: &str, binding: &str, item: Value| {
        let msg: Message = serde_json::from_value(json!({
            "message_id": 1, "from_user_id": sender, "item_list": [item]
        }))
        .unwrap();
        msg.grant_owner_turn(binding, login, b"body", Some(root.clone()))
            .unwrap()
    };
    let plain = json!({"type":1,"text_item":{"text":"电脑状态"}});
    assert!(grant("other", "other", "primary", plain.clone()).is_none());
    assert!(grant("owner", "other", "primary", plain.clone()).is_none());
    assert!(grant("owner", "owner", "secondary", plain.clone()).is_none());
    let mut quoted = plain.clone();
    quoted["ref_msg"] = json!({"title":"third party"});
    assert!(grant("owner", "owner", "primary", quoted).is_none());
    assert!(grant("owner", "owner", "primary", json!({"type":3})).is_none());
    assert_eq!(root.read_dir().unwrap().count(), 0);
    let path = grant("owner", "owner", "primary", plain).unwrap();
    assert_eq!(path, root.join(format!("{:x}", Sha256::digest(b"body"))));
    assert!(path.is_file());
}
