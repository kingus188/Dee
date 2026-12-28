use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(PartialEq)]
pub(super) struct Message {
    pub chat: String,
    pub mid: String,
    pub body: String,
    pub url: Url,
}

impl Message {
    pub(super) fn matches(&self, data: &Value) -> Read<bool> {
        if data["id"] != self.mid {
            return Err(incomplete());
        }
        if messages::deleted(data) || data.get("chatId").is_some_and(|v| v != &self.chat) {
            return Ok(false);
        }
        Ok(legacy_text(data)? == self.body)
    }
}

// Preserve the UTF-16 limit and media placeholders used by existing delivery receipts.
pub(in crate::channels) fn legacy_text(data: &Value) -> Read<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]*>").unwrap());
    static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)<img\b").unwrap());
    let body = &data["body"];
    let content = body["content"].as_str().ok_or_else(incomplete)?;
    let plain = match body["contentType"].as_str() {
        Some("html") => TAG.replace_all(content, " "),
        Some("text") => content.into(),
        None if body.get("contentType").is_none() => content.into(),
        _ => return Err(incomplete()),
    };
    let plain = plain
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let normalized = plain
        .split(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let units: Vec<_> = normalized.encode_utf16().take(2000).collect();
    let mut parts = vec![String::from_utf16(&units).map_err(|_| incomplete())?];
    if IMG.is_match(content) {
        parts.push("[截图]".into());
    }
    if !data["attachments"].is_null() {
        for file in data["attachments"].as_array().ok_or_else(incomplete)? {
            if !file.is_object() || (!file["name"].is_null() && !file["name"].is_string()) {
                return Err(incomplete());
            }
            let name = file["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("未命名附件");
            parts.push(format!("[附件：{name}]"));
        }
    }
    parts.retain(|s| !s.is_empty());
    Ok(parts.join(" "))
}
