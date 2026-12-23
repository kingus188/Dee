use super::*;
use chrono::{DateTime, SecondsFormat, Timelike, Utc};
use regex::Regex;
use std::sync::LazyLock;

const POLICY: &str = "来源时间是消息创建时间，入库时间只适用于当前摘要。两者均不证明事实生效、首次获知或当前有效。不会复原已撤销、遗忘或被合并的版本。";
const MISSING: &str = "摘要不存在、来源已失效或不符合时间边界，请重新检索";

pub(super) fn iso(ms: i64) -> Option<String> {
    let s =
        DateTime::<Utc>::from_timestamp_millis(ms)?.to_rfc3339_opts(SecondsFormat::Millis, true);
    (s.len() == 24).then_some(s)
}

pub(super) fn bound(arg: &Value) -> Output<Option<i64>> {
    let Some(s) = arg.as_str() else {
        return Ok(None);
    };
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,3})?(?:Z|[+-][0-9]{2}:[0-9]{2})$"
    ).unwrap()
    });
    if !ISO.is_match(s) {
        return Err(Failure(INVALID));
    }
    let dt = DateTime::parse_from_rfc3339(s).map_err(|_| Failure(INVALID))?;
    let ms = dt.timestamp_millis();
    if dt.offset().local_minus_utc().abs() > 14 * 3600
        || dt.nanosecond() >= 1_000_000_000
        || iso(ms).is_none()
    {
        return Err(Failure(INVALID));
    }
    Ok(Some(ms))
}

use store::Episode;

struct Window {
    before: Option<String>,
    recorded: Option<String>,
}

impl Window {
    fn new(a: &Value) -> Output<Self> {
        Ok(Self {
            before: bound(&a["sourceBefore"])?.and_then(iso),
            recorded: bound(&a["summaryRecordedBefore"])?.and_then(iso),
        })
    }

    fn allows(&self, e: &Episode) -> bool {
        self.before
            .as_ref()
            .is_none_or(|t| e.verified && e.end <= *t)
            && self
                .recorded
                .as_ref()
                .is_none_or(|t| e.recorded.as_ref().is_some_and(|v| v <= t))
    }

    fn row(&self, e: &Episode) -> Value {
        let mut temporal = json!({
            "factValidity":"unknown","supersession":"unknown","conflicts":"not_resolved","notice":POLICY,
            "sourceTime":{"start":e.start,"end":e.end,"rangeVerified":e.verified,"meaning":"source_message_creation_time"},
            "summaryRecordedAt":e.recorded,"recordedTimeVerified":e.recorded.is_some(),"recordedTimeMeaning":"current_summary_storage_time"});
        if let Some(t) = &self.before {
            temporal["sourceBefore"] = json!(t);
            temporal["withinSourceWindow"] = json!(true);
        }
        if let Some(t) = &self.recorded {
            temporal["summaryRecordedBefore"] = json!(t);
            temporal["withinRecordedWindow"] = json!(true);
        }
        json!({"id":e.id,"label":e.label,"channel":"web","periodStart":e.start,"periodEnd":e.end,
            "source":format!("conv:{}",e.cid),"sourceRevision":e.revision,"messageIds":e.ids,"temporal":temporal})
    }
}

pub(super) fn recall(db: &Connection, a: &Value) -> Output<Value> {
    let mut tokens = vec![];
    for term in a["query"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .split(|ch: char| ch.is_whitespace() || ",，、;；".contains(ch))
    {
        if term.encode_utf16().count() > 200 {
            return Err(Failure(INVALID));
        }
        if !term.is_empty() && !tokens.iter().any(|t| t == term) {
            tokens.push(term.to_owned())
        }
        if tokens.len() == 8 {
            break;
        }
    }
    if tokens.is_empty() {
        return Err(Failure(INVALID));
    }

    let window = Window::new(a)?;
    let limit = a["limit"].as_f64().unwrap_or(5.).clamp(1., 10.) as usize;
    let mut q = db.prepare(
        "WITH ranked AS (
        SELECT e.id,e.period_end,(SELECT count(*) FROM json_each(?1) t
            WHERE instr(lower(e.summary||' '||e.open_items||' '||e.label),t.value)>0) AS score
        FROM episodes e WHERE e.channel='web'
        AND (?2 IS NULL OR (e.source_time_verified=1 AND julianday(e.period_end)<=julianday(?2)))
        AND (?3 IS NULL OR julianday(e.created_at)<=julianday(?3)))
        SELECT id FROM ranked WHERE score>0 ORDER BY score DESC,period_end DESC,id ASC LIMIT 81",
    )?;
    let ids = q
        .query_map(
            params![json!(tokens).to_string(), window.before, window.recorded],
            |r| r.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut candidates = Vec::new();
    let mut scanned = 0;
    for id in ids.iter().take(80) {
        scanned += 1;
        let Some(e) = store::get(db, id)?.filter(|e| window.allows(e)) else {
            continue;
        };
        let mut hit = window.row(&e);
        hit["preview"] = json!(clip(&e.summary, 160));
        hit["truncated"] = json!(e.summary.chars().nth(160).is_some());
        e.expose(db)?;
        candidates.push(hit);
        if candidates.len() == limit {
            break;
        }
    }
    Ok(
        json!({"notice":WARNING,"scan":{"scanned":scanned,"limited":ids.len()>scanned},
        "temporalPolicy":{"factValidity":"unknown","supersession":"unknown","conflicts":"not_resolved","notice":POLICY},
        "sourceBefore":window.before,"summaryRecordedBefore":window.recorded,"candidates":candidates,
        "next":"用 read_episode 和相同时间边界核对来源。候选曝光不代表实际读取或采用。"}),
    )
}

pub(super) fn detail(db: &Connection, caller: i64, a: &Value) -> Output<Value> {
    let window = Window::new(a)?;
    let e = store::get(db, a["id"].as_str().unwrap())?
        .filter(|e| window.allows(e))
        .ok_or(Failure(MISSING))?;
    let mut out = window.row(&e);
    out["notice"] = json!(WARNING);
    out["summary"] = json!(e.summary);
    out["openItems"] = json!(e.items);
    out["level"] = json!(e.level);
    out["sourceTimeVerified"] = json!(e.verified);
    out["summaryRecordedAt"] = json!(e.recorded);
    out["readEvidence"] = store::evidence(db, &e, caller, a)?;
    let references: Vec<_> = e
        .ids
        .iter()
        .take(8)
        .map(|id| {
            json!({"tool":"read_conversation",
        "arguments":{"conversationId":e.cid,"messageId":id,"expectedSourceRevision":e.revision}})
        })
        .collect();
    out["original"] = json!({"references":references,"total":e.ids.len(),"truncated":e.ids.len()>8,"unavailable":false,"verified":false});
    out["evidence"] = json!("自动摘要有损，须按定位参数回读并核对原文。工具读取不代表用户确认。");
    Ok(out)
}
