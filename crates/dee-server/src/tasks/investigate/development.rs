use super::*;
use std::sync::Mutex;

const STALE: Fault = Fault(403, "开发授权已失效，必须由原会话用户直接发起");
const STORE: &str = "任务状态未确认，请先核对本地分支";
const UNAVAILABLE: &str = "工作目录、授权或测试配置已变更，开发任务已停止";

fn direct(db: &Connection, cid: i64, request: i64) -> Api<String> {
    db.query_row("SELECT e.text FROM entries e JOIN submissions s ON s.id=e.id AND s.conversation_id=e.conversation_id
        JOIN conversations c ON e.conversation_id=c.id
        WHERE c.id=?1 AND e.id=?2 AND e.kind='user' AND e.extra='{}' AND s.state IN ('placed','done')
        AND c.channel='web' AND c.removed=0 AND c.fork_of IS NULL AND c.archived_at IS NULL
        AND NOT EXISTS(SELECT 1 FROM source_lifecycle WHERE source='conv:'||c.id AND (revoked_at IS NOT NULL OR revision<>0))
        AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||c.id
            AND message_id IN (cast(e.id AS TEXT),'web:'||c.id||':'||e.id))",
        params![cid,request],|r|r.get(0)).optional()?.ok_or(STALE)
}

fn configured_test(name: &str) -> String {
    crate::config::env_value("INVESTIGATE_REPOS")
        .split(',')
        .filter_map(|p| p.split_once('='))
        .find(|(n, _)| n.trim() == name)
        .and_then(|(_, v)| v.split_once('#'))
        .map(|(_, s)| s.trim().to_owned())
        .unwrap_or_default()
}
fn hash(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn explicit_edit(text: &str) -> bool {
    let text = text.trim();
    if ["不要", "不需要", "无需", "仅查看", "只读"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    [
        "修复",
        "修改",
        "改动",
        "实现",
        "开发",
        "编码",
        "重构",
        "fix",
        "edit",
        "change",
        "implement",
        "develop",
        "code",
    ]
    .iter()
    .any(|word| text.contains(word) || lower.contains(word))
}

pub(super) fn authorize(db: &Connection, cid: i64, item: &mut Value) -> Api<()> {
    let request:i64=db.query_row("SELECT id FROM submissions WHERE conversation_id=?1 AND state='placed'
        AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?1 AND kind='user' AND id>submissions.id)",
        [cid],|r|r.get(0)).optional()?.ok_or(STALE)?;
    let text = direct(db, cid, request)?;
    let id = key(item).to_owned();
    let meta = &mut item["investigation"];
    let repo = string(&meta["repo"]).to_owned();
    if !text.contains(&repo) || !explicit_edit(&text) || text.trim_start().starts_with(['[', '<']) {
        return Err(STALE);
    }
    if meta["agent"] == "claude" && !editor::claude_enabled() {
        return Err(Fault(400, "未配置开发任务的 Claude 运行程序"));
    }
    if db.query_row("SELECT EXISTS(SELECT 1 FROM task_items WHERE owner=? AND json_extract(data,'$.investigation.origin')=? AND json_extract(data,'$.investigation.repo')=?)",
        params![cid,request,repo],|r|r.get::<_,bool>(0))?{return Err(Fault(409,"本次指令已经创建开发任务，请先查看进度"))}
    let prefix = if meta["kind"] == "fix" { "fix" } else { "feat" };
    meta["branch"] = json!(format!("{prefix}/pi-{id}"));
    meta["origin"] = json!(request);
    meta["sourceHash"] = json!(hash(&text));
    meta["testHash"] = json!(hash(&configured_test(&repo)));
    meta["policy"] = json!("develop");
    item["text"] = json!(format!("{repo} · 开发任务 {id}"));
    Ok(())
}

fn current(db: &Connection, item: &Value) -> Api<()> {
    let id = key(item);
    let cid = number(&item["conversationId"]);
    let meta = &item["investigation"];
    let input = direct(db, cid, number(&meta["origin"]))?;
    if meta["sourceHash"] != hash(&input)
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_runs r JOIN task_items i ON r.task=i.id
        WHERE i.id=? AND i.owner=? AND i.kind='background' AND i.data->>'status'='running'
        AND r.data->>'status'='running' AND r.data->>'kind'='investigation' AND r.expires>?)",
            params![id, cid, Utc::now().timestamp_millis()],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(STALE);
    }
    Ok(())
}

pub(super) async fn run(
    db: &Mutex<Connection>,
    item: &Value,
    repos: &Repos,
    model: Option<&crate::config::Model>,
) -> Result<String, String> {
    let meta = &item["investigation"];
    let name = string(&meta["repo"]);
    let root = repos.get(name).ok_or(UNAVAILABLE)?;
    let test = configured_test(name);
    if meta["root"] != fingerprint(root)
        || meta["testHash"] != hash(&test)
        || Utc::now()
            .timestamp_millis()
            .saturating_sub(number(&item["createdAt"]))
            >= STALE_MS
    {
        return Err(UNAVAILABLE.into());
    }
    let check = || {
        let guard = db.lock().map_err(|_| STORE)?;
        current(&guard, item).map_err(|e| e.1.to_owned())
    };
    check()?;
    let tree = workspace::prepare(root).await?;
    let summary = editor::edit(tree.dir.path(), model, meta, &check).await?;
    check()?;
    let tests = if test.is_empty() {
        "未配置测试命令".to_owned()
    } else {
        checks::run(tree.dir.path(), &test).await?
    };
    check()?;
    let branch = string(&meta["branch"]);
    let id = key(item);
    let change = tree.publish(root, branch).await?;
    let guard = db.lock().map_err(|_| STORE)?;
    current(&guard, item).map_err(|_| format!("授权已过期，分支 {branch} 可能已经创建，未合并"))?;
    let mut updated = item.clone();
    updated["investigation"]["change"] =
        json!({"base":change.base,"head":change.head,"stat":change.stat,"tests":tests});
    save(&guard, &updated).map_err(|_| STORE)?;
    Ok(format!(
        "开发任务 {id} · 本地分支 {branch}（未合并、未推送）\n{tests}\n请核对改动，确认后单独回复「确认合并 {id}」。\n{}\n{summary}",
        change.stat
    ))
}

fn parse(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("确认合并")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let id = rest
        .trim_start()
        .trim_end_matches(|c: char| c.is_whitespace() || "。.!！".contains(c));
    (id.len() == 12
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some(id)
}

fn reserve(db: &Connection, cid: i64, req: i64, id: &str, roots: &Repos) -> Api<(PathBuf, Value)> {
    let tx = db.unchecked_transaction()?;
    let input = direct(&tx, cid, req)?;
    if parse(&input) != Some(id)
        || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM submissions s WHERE s.id=?1 AND s.state='placed'
        AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?2 AND kind='user' AND id>?1))",
            params![req, cid],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(STALE);
    }
    let mut item = load(&tx, cid, "background", id)?;
    let meta = &mut item["investigation"];
    let origin = number(&meta["origin"]);
    let root = roots.get(string(&meta["repo"])).ok_or(UNKNOWN)?;
    if meta["policy"]!="develop" || !meta["change"].is_object() || meta["root"]!=fingerprint(root) ||
        origin>=req || meta["sourceHash"]!=hash(&direct(&tx,cid,origin)?) ||
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM task_runs r JOIN entries e ON e.conversation_id=?1 AND e.kind='assistant'
            AND e.id<?2 AND e.extra->>'investigationReport'=?3
            WHERE r.task=?3 AND r.data->>'kind'='investigation' AND r.data->>'status'='done'
            AND NOT EXISTS(SELECT 1 FROM source_message_revocations WHERE source='conv:'||?1
                AND message_id IN (cast(e.id AS TEXT),'web:'||?1||':'||e.id)))",params![cid,req,id],|r|r.get::<_,bool>(0))?{
        return Err(Fault(409,"任务尚未成功完成或来源已改变"))
    }
    if !meta["merge"].is_null() {
        return Err(Fault(409, "已有合并记录，请核对分支，禁止重复合并"));
    }
    // Persist admission before touching Git. An interrupted merge must not be replayed.
    meta["merge"] = json!({"request":req,"status":"unconfirmed"});
    let result = (root.clone(), meta.clone());
    save(&tx, &item)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) async fn confirmation(db: &Mutex<Connection>, cid: i64, req: i64) -> Option<String> {
    let (root, meta, id) = {
        let Ok(guard) = db.lock() else {
            return Some(STORE.into());
        };
        let text = match guard.query_row(
            "SELECT text FROM entries WHERE id=? AND conversation_id=?",
            params![req, cid],
            |r| r.get::<_, String>(0),
        ) {
            Ok(t) => t,
            Err(_) => return Some(STORE.into()),
        };
        let id = parse(&text)?;
        match repos().and_then(|roots| reserve(&guard, cid, req, id, &roots)) {
            Ok((path, m)) => (path, m, id.to_string()),
            Err(f) => return Some(format!("未合并。{}", f.1)),
        }
    };
    let branch = string(&meta["branch"]);
    let change = &meta["change"];
    let result = merge::merge(
        &root,
        branch,
        string(&change["base"]),
        string(&change["head"]),
    )
    .await;
    let (record, message) = match result {
        Ok(v) => (
            json!({"status":"merged","request":req,"result":v}),
            format!("已将 {branch} 合并到本地当前分支，未推送。{v}"),
        ),
        Err(e) => (
            json!({"status":"unconfirmed","request":req,"error":e}),
            format!("合并未确认，请先核对本地分支。{e}"),
        ),
    };
    let Ok(guard) = db.lock() else {
        return Some(STORE.into());
    };
    if !matches!(guard.execute("UPDATE task_items SET data=json_set(data,'$.investigation.merge',json(?)) WHERE id=? AND owner=? AND json_extract(data,'$.investigation.merge.request')=?",
        params![record.to_string(),id,cid,req]),Ok(1)){return Some(STORE.into())}
    Some(message)
}

#[cfg(test)]
mod tests;
