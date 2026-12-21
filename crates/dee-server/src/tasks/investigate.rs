//! Local-only investigations share the background queue, cancellation and review protocol.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

mod checks;
mod development;
mod editor;
mod legacy;
mod merge;
mod repository;
mod workspace;
pub(crate) use development::confirmation;
#[cfg(test)]
mod tests;

pub(super) const TIMEOUT_MS: i64 = 30 * 60_000;
const STALE_MS: i64 = 40 * 60_000;
const CONFIG: Fault = Fault(
    400,
    "INVESTIGATE_REPOS 应为不重复的名称=绝对路径[#测试命令]",
);
const UNKNOWN: Fault = Fault(400, "未配置仓库，请核对可用的仓库名称");
const READ_ONLY: &str = "仅只读检查，不启动编码 Agent，不执行测试命令，不修改、合并或推送代码。";
type Repos = BTreeMap<String, PathBuf>;

fn parse(value: &str) -> Api<Repos> {
    let mut repos = Repos::new();
    for pair in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (name, loc) = pair.split_once('=').ok_or(CONFIG)?;
        let name = name.trim();
        // Only development jobs consult the administrator's optional test command.
        let path = Path::new(loc.split('#').next().ok_or(CONFIG)?.trim());
        if name.is_empty()
            || name.len() > 128
            || matches!(name, "." | ".." | "constructor" | "prototype" | "__proto__")
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            || !path.is_absolute()
            || path.parent().is_none()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            || loc.chars().any(char::is_control)
            || repos.insert(name.to_owned(), path.to_owned()).is_some()
        {
            return Err(CONFIG);
        }
    }
    Ok(repos)
}

fn repos() -> Api<Repos> {
    parse(&crate::config::env_value("INVESTIGATE_REPOS"))
}

pub(super) fn names() -> String {
    match repos() {
        Ok(r) if !r.is_empty() => r.into_keys().collect::<Vec<_>>().join("、"),
        Ok(_) => "未配置".into(),
        Err(_) => "配置无效".into(),
    }
}

fn fingerprint(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

fn start(
    db: &Connection,
    cid: i64,
    args: &Value,
    repos: &Repos,
    default_agent: &str,
) -> Api<Value> {
    if !args.as_object().is_some_and(|a| {
        a.keys()
            .all(|k| matches!(k.as_str(), "repo" | "problem" | "kind" | "agent" | "mode"))
    }) {
        return Err(INVALID);
    }
    let name = string(&args["repo"]);
    let path = repos.get(name).ok_or(UNKNOWN)?;
    let problem = required(&args["problem"], 4000)?;
    let kind = string(&args["kind"]);
    let agent = args.get("agent").map(string).unwrap_or(default_agent);
    let mode = args.get("mode").map(string).unwrap_or("inspect");
    if !matches!(kind, "fix" | "feature")
        || !matches!(mode, "inspect" | "develop")
        || !matches!(agent, "codex" | "claude")
        || problem.contains('\0')
        || crate::personal::secret(problem)
    {
        return Err(INVALID);
    }
    let now = Utc::now().timestamp_millis();
    let count:i64=db.query_row("SELECT count(*) FROM task_runs WHERE data->>'kind'='investigation' AND data->>'status' IN ('running','queued')",
        [],|r|r.get(0))?;
    if count >= 2 {
        return Err(Fault(409, "已有 2 个调查任务，请等待其中一个结束"));
    }
    let id = Uuid::new_v4().simple().to_string()[..12].to_owned();
    let mut item = json!({"id":id,"conversationId":cid,"text":format!("{name} · {kind} 只读调查"),
        "createdAt":now,"status":"running","result":null,
        "investigation":{"repo":name,"kind":kind,"agent":agent,"problem":problem,"policy":"read-only","root":fingerprint(path)}});
    if mode == "develop" {
        development::authorize(db, cid, &mut item)?;
        let branch = item["investigation"]["branch"].clone();
        insert(db, cid, "background", item, now)?;
        return Ok(
            json!({"id":id,"status":"queued","policy":"develop","branch":branch,"message":"已排队。任务只处理已提交源码，完成后核对报告，合并须另行确认。"}),
        );
    }
    insert(db, cid, "background", item, now)?;
    Ok(
        json!({"id":id,"status":"queued","policy":"read-only","message":format!("已开始，任务 ID：{id}。{READ_ONLY}用 investigation_status 查看进度。")}),
    )
}

pub(super) fn tool(db: &Connection, name: &str, args: &Value, cid: i64) -> Api<Value> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    owner(&tx, cid, true)?;
    if !tx.query_row(
        "SELECT channel='web' AND fork_of IS NULL FROM conversations WHERE id=?",
        [cid],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(MISSING);
    }
    let response = if name == "investigate_issue" {
        let default = crate::config::env_value("INVESTIGATE_AGENT");
        start(
            &tx,
            cid,
            args,
            &repos()?,
            if default.is_empty() {
                "codex"
            } else {
                &default
            },
        )?
    } else {
        let id = string(&args["id"]);
        if !args.as_object().is_some_and(|a| a.len() == 1)
            || id.len() != 12
            || !id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(Fault(400, "任务 ID 格式不对"));
        }
        if name == "merge_investigation" {
            return Err(Fault(
                403,
                "请用户在原会话单独发送「确认合并 任务ID」，禁止工具代为确认",
            ));
        }
        let item = match load(&tx, cid, "background", id) {
            Ok(item) => item,
            Err(Fault(404, _))
                if !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_items WHERE id=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )? =>
            {
                return legacy::status(&tx, id, cid);
            }
            Err(f) => return Err(f),
        };
        let meta = &item["investigation"];
        if !matches!(string(&meta["policy"]), "read-only" | "develop") {
            return Err(MISSING);
        }
        let run = tx.query_row(
            "SELECT data FROM task_runs WHERE task=? AND data->>'kind'='investigation'",
            [id],
            |r| decode(r, 0),
        )?;
        json!({"id":id,"repo":meta["repo"],"kind":meta["kind"],"policy":meta["policy"],"status":run["status"],
            "agent":meta["agent"],"branch":meta["branch"],"change":meta["change"],"merge":meta["merge"],
            "startedAt":run["startedAt"],"finishedAt":run["finishedAt"],"report":run["result"],"error":run["error"]})
    };
    tx.commit()?;
    Ok(response)
}

pub(super) async fn run(
    item: &Value,
    db: &std::sync::Mutex<Connection>,
    model: Option<&crate::config::Model>,
) -> Result<String, String> {
    let repos = repos().map_err(|e| e.1)?;
    if item["investigation"]["policy"] == "develop" {
        return development::run(db, item, &repos, model).await;
    }
    inspect(item, &repos).await
}

async fn inspect(item: &Value, repos: &Repos) -> Result<String, String> {
    let meta = &item["investigation"];
    let path = repos.get(string(&meta["repo"])).ok_or(UNKNOWN.1)?;
    if meta["root"] != fingerprint(path) || meta["policy"] != "read-only" {
        return Err("调查策略或仓库配置已变化，任务已停止".into());
    }
    if Utc::now()
        .timestamp_millis()
        .saturating_sub(number(&item["createdAt"]))
        >= STALE_MS
    {
        return Err("调查已等待超过 40 分钟，请重新发起".into());
    }
    let problem = required(&meta["problem"], 4000).map_err(|e| e.1)?;
    repository::inspect(path, problem)
        .await
        .map_err(str::to_owned)
}
