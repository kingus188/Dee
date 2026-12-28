use super::*;
use regex::Regex;
use std::sync::LazyLock;

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

pub(super) fn directive(s: &str) -> Option<(&str, &str)> {
    let m=re!(r"^(?:请(?:帮我)?|帮我|麻烦(?:帮我)?)?\s*(?:回复给?|发送给|发给)\s*([^：:\n]+?)\s*[：:]\s*([\s\S]+)$").captures(s.trim())?;
    let body = m.get(2)?.as_str().trim();
    if body.is_empty() || re!(r"(?:先(?:别|不要)|暂时(?:别|不要)|暂不|不要|别)(?:发送|发出去|发|回复)(?:[了吧啊呀]|给(?:他|她|对方))?[。.!！?？\s]*$|(?:这样|这么)(?:回(?:复)?|说|写)(?:可以|行|合适|妥当|好吗|怎么样|好不好|行不行)[吗么呢]?[。.!！?？\s]*$").is_match(body){return None}
    Some((m.get(1)?.as_str().trim(), body))
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

pub(super) fn explicit(s: &str, name: &str) -> bool {
    if let Some((who, _)) = directive(s) {
        return same(who, name);
    }
    [re!(r"^(?:请(?:帮我)?|帮我|麻烦(?:帮我)?)?\s*(?:拟(?:一?个)?回复给?|起草回复给?|回复给?)\s*([^：:\n]+?)(?:[：:][\s\S]*)?$"),
    re!(r"^(?:请(?:帮我)?|帮我|麻烦(?:帮我)?)?\s*(?:给|向)\s*(.+?)\s*(?:拟(?:一?个)?|写(?:一?个)?|起草(?:一?个)?)回复(?:[：:][\s\S]*)?$")]
    .iter().any(|r|r.captures(s.trim()).is_some_and(|m|same(&m[1],name)))
}

fn clean(s: &str) -> &str {
    s.trim()
        .trim_end_matches(|ch: char| ch.is_whitespace() || "。.!！".contains(ch))
}

pub(super) fn confirmation(s: &str) -> Option<&str> {
    let mut s = clean(s);
    for _ in 0..3 {
        let Some((a, b)) = [
            ('「', '」'),
            ('『', '』'),
            ('“', '”'),
            ('"', '"'),
            ('‘', '’'),
            ('\'', '\''),
        ]
        .into_iter()
        .find(|(a, b)| s.starts_with(*a) && s.ends_with(*b)) else {
            break;
        };
        s = clean(s.strip_prefix(a)?.strip_suffix(b)?);
    }
    let m = re!(r"^(?:确认发送|确认回复|确认|发送|发吧|发出去|可以发送|可以发)[\s:：,，]*(.*)$")
        .captures(s)?;
    let rest = m.get(1)?.as_str();
    if rest.contains(['「', '」', '『', '』', '“', '”', '"', '‘', '’']) {
        return None;
    }
    let prefix = re!(r"(?i)^(?:发?给|to\s+)\s*");
    Some(rest[prefix.find(rest).map_or(0, |m| m.end())..].trim())
}

#[derive(PartialEq, Debug)]
pub(super) enum Intent {
    Enable,
    Stop,
    Decline,
    None,
}
pub(super) fn intent(s: &str) -> Intent {
    let s = clean(s);
    if s.starts_with(['[', '<', '「', '『', '“', '"', '‘', '\''])
        || re!(r"[?？]|是否|能否|如何|怎么|什么|可不可以|能不能|要不要|有没有|了没有|[吗么呢]$")
            .is_match(s)
    {
        return Intent::None;
    }
    let mut parts = s
        .split(['，', ',', '；', ';', '。', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let Some(cmd) = parts.pop() else {
        return Intent::None;
    };
    let context = re!(
        r"^(?:我)?(?:今天|明天|这几天|目前|现在|接下来)?(?:要|正在|在)?(?:出差|休假|开会|全天开会|全天会议|忙|不在|离线|外出)(?:中|了|一会儿|半天|[一二两三四五六七八九十\d]+天)?$"
    );
    let back = re!(r"^(?:我)?(?:回来了|出差结束了|休假结束了|会议结束了|开完会了|状态结束了)$");
    if parts.iter().all(|p|context.is_match(p)||back.is_match(p)) &&
        (back.is_match(cmd)||re!(r"(?i)^(?:(?:请(?:帮我)?|帮我)?(?:停止|关闭|取消|暂停|停掉)(?:Teams\s*)?|(?:请)?(?:不要再?|不用再?|别再?|不再|不需要))自动(?:回复|代回|回)(?:了)?$").is_match(cmd)){
        return Intent::Stop
    }
    if re!(r"(?:不要|别|不用|不能|不许|不想|不需要|不允许|没有|没让|并非|不是).*(?:开启|启用|设置|打开|停止|关闭|取消|暂停|自动|替我|代我)").is_match(s){return Intent::Decline}
    if parts.iter().all(|p|context.is_match(p)) && (re!(r"(?i)^(?:(?:请(?:帮我)?|帮我|麻烦(?:帮我)?)\s*(?:(?:开启|启用|设置|打开)\s*)?|(?:开启|启用|设置|打开)\s*)(?:Teams\s*)?自动(?:回复|代回|回|答复|回应|应答)(?:一下)?(?:找我的人|所有找我的人|给找我的人|私聊消息)?$").is_match(cmd) ||
        !parts.is_empty()&&re!(r"^(?:请)?(?:替我|代我)回(?:复)?(?:一下)?(?:找我的人)?$").is_match(cmd)){
        return Intent::Enable
    }
    Intent::None
}

pub(super) fn away_confirm(s: &str, id: i64) -> bool {
    re!(r"^确认开启自动回复\s+草稿\s+([0-9]+)$")
        .captures(clean(s))
        .is_some_and(|m| m[1].parse::<i64>() == Ok(id))
}

pub(super) fn authorize(db: &Connection, u: &Input, d: &Draft) -> Action<()> {
    ensure(
        d.state == "pending" && d.kind == "reply" && d.cid == u.cid && d.rev == u.rev && fresh(d),
        "草稿已过期、失效或已发送",
    )?;
    let mut q=db.prepare("SELECT id,label FROM teams_actions WHERE cid=?1 AND kind='reply' AND state='pending'
        AND created>?2 AND id IN (SELECT max(id) FROM teams_actions WHERE cid=?1 AND kind='reply' GROUP BY chat)")?;
    let pending = q
        .query_map(params![u.cid, ms() - TTL], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure(pending.iter().any(|(id, _)| *id == d.id), "草稿已被替换")?;
    let who = name(&d.label);
    if let Some((target, body)) = directive(&u.text) {
        return ensure(
            u.request == d.origin && d.floor == d.origin && same(target, who) && body == d.body,
            "目标、原文或授权来源不匹配",
        );
    }
    let rest = confirmation(&u.text).ok_or(Fault("需要明确确认发送"))?;
    ensure(
        d.floor < u.request
            && u.shown(db, d.floor, |s| {
                let mark = format!("草稿 {}", d.id);
                s.match_indices(&mark)
                    .any(|(i, _)| !s[i + mark.len()..].starts_with(|ch: char| ch.is_ascii_digit()))
                    && s.contains(&d.label)
                    && s.match_indices(&d.body).any(|(i, _)| {
                        let left = &s[..i];
                        let right = &s[i + d.body.len()..];
                        (left.is_empty() || left.ends_with(['\n', '：', ':', '「', '“']))
                            && (right.is_empty() || right.starts_with(['\n', '\r', '」', '”']))
                    })
            })?,
        "确认前必须在助手正文中完整展示草稿编号、目标和全文",
    )?;
    ensure(
        rest == format!("草稿 {}", d.id)
            || (same(rest, who)
                && pending
                    .iter()
                    .filter(|(_, label)| same(name(label), who))
                    .count()
                    == 1)
            || (rest.is_empty() && d.explicit && pending.len() == 1),
        "确认目标不明确或附加了其他要求，请指定草稿编号",
    )
}
