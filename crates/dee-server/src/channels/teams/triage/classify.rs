use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub(super) struct Rules {
    dm: bool,
    mention: bool,
    senders: Vec<String>,
    keywords: Vec<String>,
}

impl Rules {
    pub(super) fn parse(config: &Value) -> Read<Self> {
        serde_json::from_value(
            config
                .get("important")
                .cloned()
                .unwrap_or(json!({"dm":true})),
        )
        .map_err(|_| error(409, "Teams 重要消息规则无效"))
    }

    fn matches(&self, dm: bool, mentioned: bool, sender: &Value, body: &str) -> bool {
        if dm && self.dm || mentioned && self.mention {
            return true;
        }
        let names = [
            text(&sender["id"]).to_lowercase(),
            text(&sender["displayName"]).to_lowercase(),
        ];
        let body = body.to_lowercase();
        self.senders
            .iter()
            .any(|s| !s.is_empty() && names.contains(&s.to_lowercase()))
            || self
                .keywords
                .iter()
                .any(|k| !k.is_empty() && body.contains(&k.to_lowercase()))
    }
}

fn classify(body: &str, directed: bool, urgent: bool) -> (&'static str, bool, &'static str) {
    static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)请|麻烦|帮忙|需要你|能否|可以.{0,8}吗|你.{0,8}(?:能|负责|处理)|\b(?:please|could you|can you|would you|need you to)\b").unwrap()
    });
    static ACTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)确认|检查|核对|审批|评审|审核|处理|提交|提供|整理|回复|修复|排查|完成|发给|发送|更新|看一下|看看|\b(?:review|check|approve|send|fix|investigate|update|reply|confirm|submit|provide)\b").unwrap()
    });
    static NEGATIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)无需|不用|不必|不要|供参考|\b(?:fyi|no action|no need|do not|don't)\b")
            .unwrap()
    });
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)马上|立即|尽快|截止|之前|今天|明天|紧急|\b(?:asap|urgent|deadline|today|tomorrow|immediately|before|by\s+\d)\b").unwrap()
    });
    if !directed || !REQUEST.is_match(body) || !ACTION.is_match(body) || NEGATIVE.is_match(body) {
        (
            "unclear",
            false,
            "尚不能确认这条消息需要你采取行动，不自动记为待办。",
        )
    } else if urgent {
        (
            "now",
            true,
            "对方标记了高优先级，且消息中有面向你的行动请求，建议优先核对。",
        )
    } else if TIME.is_match(body) {
        (
            "unclear",
            true,
            "消息中有行动请求和时效词，但紧迫程度或具体截止尚未核实，请先核对原文。",
        )
    } else {
        (
            "later",
            true,
            "消息中有面向你的行动请求，可以确认后记为待办。请核对紧迫程度。",
        )
    }
}

pub(super) fn digest(v: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            json!([
                v["id"],
                v["createdDateTime"],
                v["lastEditedDateTime"],
                v["lastModifiedDateTime"],
                v["body"],
                v["from"]["user"],
                v["mentions"],
                v["importance"],
                v["webUrl"],
                v["attachments"],
                v["messageType"]
            ])
            .to_string()
        )
    )
}

pub(super) fn suggestion(
    rules: &Rules,
    chat: &Value,
    me: &str,
    v: &Value,
    stamp: [i64; 4],
) -> Read<Option<Value>> {
    let cid = id(&chat["id"])?;
    let mid = id(&v["id"])?;
    let m = messages::message(v, cid, me, false);
    if m["direction"] != "in" || v["messageType"] != "message" {
        return Ok(None);
    }
    let dm = chat["kind"] == "oneOnOne";
    let mentioned = v["mentions"]
        .as_array()
        .is_some_and(|items| items.iter().any(|i| i["mentioned"]["user"]["id"] == me));
    let body = text(&m["text"]);
    if !rules.matches(dm, mentioned, &v["from"]["user"], body) {
        return Ok(None);
    }
    let (attention, suggest, reason) = classify(
        body,
        dm || mentioned,
        matches!(text(&v["importance"]), "high" | "urgent"),
    );
    let time = timestamp(&m["createdAt"])?.with_timezone(&Utc);
    let label = if dm {
        format!("私聊「{}」", text(&m["senderName"]))
    } else {
        format!(
            "群聊「{}」",
            chat["topic"]
                .as_str()
                .filter(|t| !t.is_empty())
                .unwrap_or("未命名")
        )
    };
    // Keep the UI revision inside Number.isSafeInteger. Both ledgers and edits invalidate it.
    let hash = Sha256::digest(json!([stamp, digest(v), chat["kind"]]).to_string());
    let revision = u64::from_be_bytes(hash[..8].try_into().unwrap()) >> 11;
    let mut item = json!({"id":format!("{cid}:{mid}"),"chatId":cid,"chatLabel":label,
        "revision":revision,"senderName":m["senderName"],"createdAt":time.to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
        "text":body.chars().take(1600).collect::<String>(),"attention":attention,"suggestTodo":suggest,"reason":reason,
        "uncertainty":"规则初筛，未回复不代表未完成，责任和截止时间请核对原文。",
        "suggestedTitle":format!("跟进 Teams 请求（{} UTC）",time.format("%Y-%m-%d %H:%M"))});
    if let Some(url) = m.get("sourceUrl") {
        item["sourceUrl"] = url.clone()
    }
    Ok(Some(item))
}
