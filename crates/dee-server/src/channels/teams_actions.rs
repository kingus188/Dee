//! Teams text actions. Only a live private web submission can authorize changes.
use super::*;
use chrono::Utc;
use rusqlite::{Transaction, TransactionBehavior, params};

mod authorization;
mod away;
mod delivery;
mod drafts;
#[cfg(test)]
mod tests;
pub use delivery::{auto_reply, is_auto_reply};
use drafts::*;

const TTL: i64 = 1_800_000;
const INVALID_INPUT: &str = "Teams 工具参数无效";
const STALE: &str = "授权来源已变化、不可用或不属于当前会话";
const BLOCKED: &str = "该聊天有结果未知的发送，请先在 Teams 核实，禁止重发";
const UNKNOWN: &str = "Teams 发送结果未知，可能已经送达，请先核实，禁止重发";
const DISCONNECTED: &str = "Teams 发送未启用或无法核对当前账号";
const MAX: i64 = 9_007_199_254_740_991;

#[derive(Debug)]
struct Fault(&'static str);
impl From<rusqlite::Error> for Fault {
    fn from(_: rusqlite::Error) -> Self {
        Self("Teams 草稿存储失败，请核对状态")
    }
}
impl From<Reply> for Fault {
    fn from(_: Reply) -> Self {
        Self("Teams 访问或来源复核失败")
    }
}
type Action<T> = Result<T, Fault>;
fn ensure(ok: bool, why: &'static str) -> Action<()> {
    if ok { Ok(()) } else { Err(Fault(why)) }
}
fn ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn tools() -> Vec<Value> {
    let id = json!({"type":"integer","minimum":1,"maximum":MAX});
    let spec = |name: &str, description: &str, p: Value, required: &[&str]| {
        json!({"name":name,"description":description,
        "parameters":{"type":"object","properties":p,"required":required,"additionalProperties":false}})
    };
    let draft = json!({"draftId":id});
    vec![
        spec(
            "teams_reply_status",
            "只读查询本会话草稿和结果未知的自动代回，不重发。",
            draft.clone(),
            &[],
        ),
        spec(
            "resolve_teams_auto_reply",
            "仅按用户完整的核实指令记录自动代回结果，不重发。",
            json!({"attemptId":id}),
            &["attemptId"],
        ),
        spec(
            "resolve_teams_reply",
            "用户核实后按完整指令记录草稿已发送、未发送或取消，不重发。",
            draft.clone(),
            &["draftId"],
        ),
        spec(
            "draft_teams_reply",
            "按唯一私聊姓名或群名保存 Teams 纯文本草稿。展示编号、目标和全文。确认已有草稿时禁止重写。",
            json!({"chat":{"type":"string","maxLength":256},"text":{"type":"string","maxLength":2000}}),
            &["chat", "text"],
        ),
        spec(
            "send_teams_reply",
            "只发送指定草稿。须用户明确「回复 姓名：完整原文」或对已展示的原稿明确确认。未知结果禁止重发。",
            draft.clone(),
            &["draftId"],
        ),
        spec(
            "set_away_reply",
            "用户明确要求开启自动代回才准备草稿。原样展示范围、固定截止时间和全文，等待确认。仅明确时长才填 hours，默认当天结束。",
            json!({"status":{"type":"string","maxLength":40},"reply":{"type":"string","maxLength":500},"hours":{"type":"number","exclusiveMinimum":0,"maximum":720}}),
            &["status", "reply"],
        ),
        spec(
            "confirm_away_reply",
            "完整展示后，用户单独说「确认开启自动回复 草稿 N」才批准原编号，不能改内容或顺延。",
            draft,
            &["draftId"],
        ),
        spec(
            "clear_away_reply",
            "用户明确停止或说回来了时停止自动回复并取消待确认草稿。",
            json!({}),
            &[],
        ),
    ]
}

fn validate(a: &Value, p: &Value) -> Action<()> {
    let fields = a.as_object().ok_or(Fault(INVALID_INPUT))?;
    ensure(
        p["required"]
            .as_array()
            .unwrap()
            .iter()
            .all(|k| fields.contains_key(text(k)))
            && fields.iter().all(|(k, v)| {
                let def = &p["properties"][k];
                match text(&def["type"]) {
                    "string" => v.as_str().is_some_and(|s| {
                        !s.trim().is_empty()
                            && s.encode_utf16().count()
                                <= def["maxLength"].as_u64().unwrap() as usize
                            && !s
                                .chars()
                                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                            && !crate::personal::secret(s)
                    }),
                    "integer" => v.as_i64().is_some_and(|v| (1..=MAX).contains(&v)),
                    "number" => v.as_f64().is_some_and(|v| v > 0. && v <= 720.),
                    _ => false,
                }
            }),
        INVALID_INPUT,
    )
}

#[derive(PartialEq)]
struct Input {
    cid: i64,
    request: i64,
    rev: i64,
    text: String,
}

fn visible(db: &Connection, cid: i64, rev: i64, entry: i64) -> Action<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM conversations c JOIN entries e ON e.conversation_id=c.id
        LEFT JOIN source_lifecycle l ON l.source='conv:'||c.id
        WHERE c.id=?1 AND e.id=?2 AND c.channel='web' AND c.removed=0 AND c.archived_at IS NULL AND c.fork_of IS NULL
        AND l.revoked_at IS NULL AND coalesce(l.revision,0)=?3 AND NOT EXISTS(
            SELECT 1 FROM source_message_revocations WHERE source='conv:'||c.id
            AND message_id IN (cast(e.id AS TEXT),'web:'||c.id||':'||e.id)))",params![cid,entry,rev],|r|r.get(0))?)
}

impl Input {
    fn load(db: &Connection, cid: i64, request: i64) -> Action<Self> {
        let (text,rev)=db.query_row("SELECT e.text,coalesce(l.revision,0) FROM entries e
            JOIN submissions s ON s.id=e.id AND s.conversation_id=e.conversation_id
            LEFT JOIN source_lifecycle l ON l.source='conv:'||e.conversation_id
            WHERE e.conversation_id=?1 AND e.id=?2 AND e.kind='user' AND e.extra='{}' AND s.state='placed'
            AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?1 AND kind='user' AND id>?2)",
            params![cid,request],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?.ok_or(Fault(STALE))?;
        ensure(
            cid > 0
                && request > 0
                && rev >= 0
                && visible(db, cid, rev, request)?
                && !text.trim().is_empty()
                && !text.trim().starts_with(['[', '<']),
            STALE,
        )?;
        Ok(Self {
            cid,
            request,
            rev,
            text: text.trim().into(),
        })
    }

    fn shown(&self, db: &Connection, after: i64, matches: impl Fn(&str) -> bool) -> Action<bool> {
        let mut q = db.prepare(
            "SELECT e.id,e.text FROM entries e JOIN submissions s
            ON s.id=e.extra->>'turn' AND s.conversation_id=e.conversation_id AND s.state='done'
            WHERE e.conversation_id=?1 AND e.kind='assistant' AND e.id>?2 AND e.id<?3
            AND e.extra=json_object('turn',s.id) AND s.id>=?2 ORDER BY e.id DESC LIMIT 100",
        )?;
        let mut rows = q.query(params![self.cid, after, self.request])?;
        while let Some(r) = rows.next()? {
            if matches(&r.get::<_, String>(1)?) && visible(db, self.cid, self.rev, r.get(0)?)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub async fn tool(
    app: &App,
    name: &str,
    args: &Value,
    cid: i64,
    request: i64,
) -> Option<Result<Value, String>> {
    let spec = tools().into_iter().find(|t| t["name"] == name)?;
    let run = async {
        validate(args, &spec["parameters"])?;
        let input = {
            let db = app.locked();
            let input = Input::load(&db, cid, request)?;
            init(&db)?;
            input
        };
        let key = args["draftId"]
            .as_i64()
            .or_else(|| args["attemptId"].as_i64())
            .unwrap_or_default();
        match name {
            "draft_teams_reply" => {
                delivery::draft(
                    app,
                    &input,
                    text(&args["chat"]).trim(),
                    text(&args["text"]).trim(),
                )
                .await
            }
            "send_teams_reply" => delivery::send(app, &input, key).await,
            "resolve_teams_reply" | "resolve_teams_auto_reply" => {
                let _guard = delivery::SENDING.lock().await;
                change(&app.locked(), &input, |db| {
                    resolve(db, &input, key, name == "resolve_teams_auto_reply")
                })
            }
            "teams_reply_status" => change(&app.locked(), &input, |db| status(db, &input, key)),
            "clear_away_reply" => change(&app.locked(), &input, |db| away::stop(db, &input)),
            _ => {
                let (_, scope) = delivery::configured()?;
                change(&app.locked(), &input, |db| {
                    if name == "set_away_reply" {
                        away::prepare(db, &input, args, &scope)
                    } else {
                        away::confirm(db, &input, key, &scope)
                    }
                })
            }
        }
    };
    Some(run.await.map_err(|e: Fault| e.0.to_owned()))
}

fn change<T>(db: &Connection, u: &Input, f: impl FnOnce(&Connection) -> Action<T>) -> Action<T> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    ensure(Input::load(&tx, u.cid, u.request)? == *u, STALE)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}
