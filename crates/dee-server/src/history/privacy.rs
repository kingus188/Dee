use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

fn matches(s: &str) -> bool {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ix)
        (?:github_pat_|gh[pousr]_|sk-|xox[baprs]-)[a-z0-9_-]{8,}
        |(?:AKIA|ASIA)[0-9a-z]{16}
        |(?:bearer|basic)\s+[a-z0-9._~+/=-]{4,}
        |(?:pass(?:word|wd|phrase)|secret|token|api[_\s-]?key|密码|口令|密钥|令牌|authorization|cookie)["'\s]*(?:[:=：]|\bis\b|是|为)\s*\S
        |(?:验证码|动态码|verification\s+code|one[-\s]time\s+(?:code|pass(?:word))|\botp\b)["'\s]*(?:是|为|is|[:=：])?\s*\d{4,8}
        |(?:身份证|护照|银行(?:卡|账号)|信用卡|passport|social\s+security|\bssn\b|bank\s+account|credit\s+card)["'\s]*(?:号码?|number|no\.?|is|是|为|[:=：])?\s*[:=：]?\s*[a-z0-9][a-z0-9\s-]{5,}
        |\d{3}-\d{2}-\d{4}
        |[1-9]\d{5}(?:19|20)\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])\d{3}[\dx]
        |eyJ[a-z0-9_-]{5,}\.[a-z0-9_-]+\.[a-z0-9_-]+
        |https?://[^\s/@]+:[^\s/@]+@
        |data:[^,\s]*;base64,|<think(?:ing)?>|<tool_call>
        |"(?:toolCalls?|toolResult|thinking|attachments?|parts)"\s*:
        "#).unwrap()
    });
    crate::personal::secret(s) || PRIVATE.is_match(s)
}

pub(super) fn sensitive(s: &str) -> bool {
    if matches(s) {
        return true;
    }
    // Check escaped JSON before any preview, clipping or keyword matching.
    if !s.contains('\\') {
        return false;
    }
    let Some(start) = s.find('{') else {
        return false;
    };
    let Some(end) = s.rfind('}') else {
        return false;
    };
    let Some(raw) = s.get(start..=end) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return true;
    };
    if matches(&v.to_string()) {
        return true;
    }
    let mut pending = vec![&v];
    while let Some(item) = pending.pop() {
        match item {
            Value::String(text) if matches(text) => return true,
            Value::Array(items) => pending.extend(items),
            Value::Object(map) => pending.extend(map.values()),
            _ => {}
        }
    }
    false
}
