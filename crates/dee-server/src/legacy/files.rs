use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::LazyLock;

// Reverse buildUserContent, then require a byte-for-byte round trip through the live parser.
// PDF/DOCX markers contain extracted text, not the uploaded bytes. Never run extractors here.
pub(super) fn user(content: &Value) -> Option<(String, Value)> {
    if let Some(text) = content.as_str() {
        return valid(text).then(|| (text.to_owned(), json!({})));
    }
    static MARK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"^<附件 name="([^"]+)" type="([^"]+)" size="([0-9]+)"(/?)>"#).unwrap()
    });
    let parts = content.as_array()?;
    if !(1..=11).contains(&parts.len()) {
        return None;
    }
    let mut text = "";
    if let Some(first) = parts[0]["text"]
        .as_str()
        .filter(|s| !s.starts_with("<附件"))
    {
        if !valid(first) || parts[0] != json!({"type":"text","text":first}) {
            return None;
        }
        text = first;
    }
    let files = &parts[usize::from(!text.is_empty())..];
    let mut input = Vec::new();
    let mut rest = files.iter();
    while let Some(part) = rest.next() {
        let s = part["text"].as_str()?;
        let m = MARK.captures(s)?;
        let (name, mime) = (&m[1], &m[2]);
        if input.len() >= 5
            || name.encode_utf16().count() > 100
            || name.contains(['\\', '/'])
            || name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "pdf" | "docx"))
            || crate::personal::secret(s)
        {
            return None;
        }
        let data = if m[4].is_empty() {
            let body = s[m.get(0)?.end()..]
                .strip_prefix('\n')?
                .strip_suffix("\n</附件>")?;
            if !mime.starts_with("text/") || body.len() > 200 * 1024 {
                return None;
            }
            STANDARD.encode(body)
        } else {
            if !mime.starts_with("image/") {
                return None;
            }
            rest.next()?["data"].as_str()?.to_owned()
        };
        input.push(json!({"name":name,"mimeType":mime,"data":data}));
    }
    if input.is_empty() {
        return None;
    }
    let (summaries, decoded) =
        crate::conversations::attachments::parse(&json!({"attachments":input})).ok()?;
    (decoded == files).then(|| {
        (
            text.to_owned(),
            json!({"attachments":summaries,"parts":decoded}),
        )
    })
}

fn valid(text: &str) -> bool {
    // Web's Teams quote is a rendered label with no source/message ID. XML quotes are WeChat.
    let lower = text.trim_start().to_ascii_lowercase();
    !lower.is_empty()
        && text.encode_utf16().count() <= 8000
        && !text.contains('\0')
        && !crate::personal::secret(text)
        && ![
            "[teams",
            "[引用 teams",
            "[引用：",
            "[定时提醒]",
            "[计划任务]",
            "[后台任务结果]",
            "<引用>",
            "<附件",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}
