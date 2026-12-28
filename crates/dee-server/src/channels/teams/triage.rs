//! Teams review is read-only until a user confirms a Daylight action.
use super::*;
use crate::api::reply::failure;
use chrono::Utc;
use classify::Rules;
use settings::Settings;
use std::sync::Arc;

pub(super) mod archive;
mod cache;
mod classify;
pub(crate) mod digest;
pub(super) mod media;
pub(crate) use media::screenshot;
mod settings;
mod sync;
#[cfg(test)]
mod tests;

pub(super) use cache::{clear, observe};
pub(super) use sync::{chats, scan};

const DAY: i64 = 86_400_000;
static SYNC: Mutex<()> = Mutex::const_new(());

pub(super) fn scope(a: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!([a["tenantId"], a["clientId"], a["username"]]).to_string())
    )
}

pub(super) fn source() -> Option<PathBuf> {
    if env::var("PI_OFFLINE").as_deref() == Ok("1") {
        return None;
    }
    env::var_os("TEAMS_CONFIG_DIR")
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).join("teams-forward-config.json"))
        .filter(|p| p.is_file())
}

pub(super) fn ledger(app: &App) -> PathBuf {
    app.locked()
        .path()
        .filter(|name| !name.is_empty())
        .map(|name| Path::new(name).with_file_name("agent.sqlite"))
        .unwrap_or_default()
}

fn changed() -> Reply {
    error(409, "来源已回复、编辑、撤回、过期或建议已处理，请刷新列表")
}

fn overview(store: &Store<'_>, identity: Option<&str>) -> Read<Value> {
    let db = store.lock()?;
    let ledger = legacy(store.legacy)?;
    let old = ledger.as_ref();
    let settings = settings::load(&db, old)?;
    let (items, truncated, last) = if let Some(key) = identity {
        let (items, truncated) = cache::list(&db, old, key)?;
        let last = db
            .query_row(
                "SELECT success FROM teams_triage_sync WHERE scope=?",
                [key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(failure)?;
        (items, truncated, last)
    } else {
        (vec![], false, None)
    };
    let at = Utc::now();
    let stale = last
        .as_ref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .is_none_or(|t| {
            let age = at.timestamp_millis() - t.timestamp_millis();
            age < 0 || age > settings.delay(at, 0).as_millis() as i64 + 60_000
        });
    Ok(
        json!({"enabled":identity.is_some(),"settings":settings,"items":items,"truncated":truncated,"lastSuccessAt":last,"stale":stale}),
    )
}

fn action(body: &Value) -> Read<(&str, i64, &str)> {
    let source = text(&body["id"]);
    let invalid = || error(400, "Teams 建议操作无效，请刷新后重试");
    let revision = body["revision"]
        .as_i64()
        .filter(|n| (0..=9_007_199_254_740_991).contains(n))
        .ok_or_else(invalid)?;
    let action = text(&body["action"]);
    if source.is_empty()
        || source.len() > 2048
        || source.chars().any(char::is_control)
        || !matches!(action, "create" | "dismiss" | "snooze")
    {
        return Err(invalid());
    }
    Ok((source, revision, action))
}

fn current(
    db: &Connection,
    old: Option<&Connection>,
    identity: &str,
    key: &str,
    revision: i64,
) -> Read<Value> {
    cache::list(db, old, identity)?
        .0
        .into_iter()
        .find(|i| i["id"] == key && i["revision"] == revision)
        .ok_or_else(changed)
}

async fn act(app: &App, store: &Store<'_>, path: &Path, b: &Value) -> Read<Value> {
    let (key, revision, action) = action(b)?;
    let identity = scope(&account(path)?);
    let item = {
        let db = store.lock()?;
        let ledger = legacy(store.legacy)?;
        let old = ledger.as_ref();
        if action == "create"
            && let Some(task) = cache::created(&db, old, key)?
        {
            return Ok(json!({"ok":true,"taskId":task}));
        }
        let item = current(&db, old, &identity, key, revision)?;
        if action != "create" {
            cache::decide(
                &db,
                &item,
                if action == "dismiss" {
                    "dismissed"
                } else {
                    "snoozed"
                },
                None,
            )?;
            return Ok(json!({"ok":true}));
        }
        item
    };
    if item["suggestTodo"] != true {
        return Err(error(409, "这条消息还没有明确的行动请求，请先核对原文"));
    }
    let business = app
        .business
        .as_ref()
        .ok_or_else(|| error(503, "Daylight 业务数据库未连接"))?;
    sync::refresh(store, path, &identity, Some(&item)).await?;
    let _reader = TEAMS.lock().await;
    let check = || {
        if scope(&account(path)?) != identity
            || current(
                &*store.lock()?,
                legacy(store.legacy)?.as_ref(),
                &identity,
                key,
                revision,
            )? != item
        {
            return Err(changed());
        }
        Ok(())
    };
    check()?;
    let task = business.teams_task(&item, check).await?;
    cache::decide(&*store.lock()?, &item, "created", Some(&task))?;
    Ok(json!({"ok":true,"taskId":task}))
}

async fn handle(app: &App, path: &str, b: &Value) -> Read<Value> {
    let legacy = ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &legacy,
    };
    cache::init(&store)?;
    if path.ends_with("/settings") {
        return settings::save(&*store.lock()?, &b["settings"]);
    }
    let source = source();
    if path == "/api/teams/triage" {
        let identity = source
            .as_deref()
            .map(account)
            .transpose()?
            .as_ref()
            .map(scope);
        return overview(&store, identity.as_deref());
    }
    if path.ends_with("/act") {
        action(b)?;
    }
    let file = source.ok_or_else(|| error(503, "Teams 同步未连接，不能核对当前来源"))?;
    let _sync = SYNC.lock().await;
    if path.ends_with("/act") {
        return act(app, &store, &file, b).await;
    }
    let identity = scope(&account(&file)?);
    sync::refresh(&store, &file, &identity, None).await?;
    overview(&store, Some(&identity))
}

pub(crate) async fn dispatch(app: &App, method: &str, path: &str, b: &Value) -> Option<Reply> {
    if !matches!(
        (method, path),
        ("GET", "/api/teams/triage")
            | (
                "POST",
                "/api/teams/triage/settings"
                    | "/api/teams/triage/refresh"
                    | "/api/teams/triage/act"
            )
    ) {
        return None;
    }
    Some(match handle(app, path, b).await {
        Ok(data) => (200, data),
        Err(reply) => reply,
    })
}

// Only the explicitly configured consumer owns a live digest lease. Never call from browsing or manual sync.
async fn auto_replies(app: &App, claim: &mut digest::Claim) -> Read<()> {
    let mut seen = std::collections::HashSet::new();
    for item in claim.active.clone().iter().rev() {
        if !text(&item["chatLabel"]).starts_with("私聊「")
            || !seen.insert(text(&item["chatId"]).to_owned())
        {
            continue;
        }
        digest::validate(app, claim, false)?;
        match super::actions::auto_reply(app, item).await {
            Ok(Some(note)) => digest::note(app, claim, text(&item["id"]), &note)?,
            Ok(None) => {}
            Err(_) => eprintln!("Teams 授权代回未完成，请核对代回状态"),
        }
    }
    Ok(())
}

pub(crate) async fn work(app: Arc<App>) {
    if let Err((status, _)) = digest::init(&app.locked()) {
        eprintln!("Teams 送达状态恢复失败 ({status})")
    }
    tokio::join!(poll(&app, false), poll(&app, true));
}

async fn poll(app: &App, history: bool) {
    let legacy_path = ledger(app);
    let store = Store {
        local: &app.db,
        legacy: &legacy_path,
    };
    let mut last = None::<Instant>;
    let mut failures = 0u32;
    loop {
        let settings = || -> Read<Settings> {
            cache::init(&store)?;
            let db = store.lock()?;
            if !history {
                db.execute(
                    "DELETE FROM teams_triage_candidates WHERE created<?",
                    [Utc::now().timestamp_millis() - DAY],
                )
                .map_err(failure)?;
            }
            settings::load(&db, legacy(&legacy_path)?.as_ref())
        };
        if let Some(path) = source() {
            match settings() {
                Ok(s)
                    if s.enabled
                        && last.is_none_or(|t| {
                            t.elapsed()
                                >= if history {
                                    s.archive_delay(failures)
                                } else {
                                    s.delay(Utc::now(), failures)
                                }
                        }) =>
                {
                    if history {
                        match archive::collect(&store, &path).await {
                            Ok(()) => failures = 0,
                            Err((status, _)) => {
                                failures = (failures + 1).min(16);
                                eprintln!("Teams 历史归档未完成 ({status})");
                            }
                        }
                        last = Some(Instant::now());
                    } else if let Ok(_guard) = SYNC.try_lock() {
                        let result = async {
                            let identity = scope(&account(&path)?);
                            sync::refresh(&store, &path, &identity, None).await?;
                            digest::schedule(
                                &*store.lock()?,
                                legacy(&legacy_path)?.as_ref(),
                                &identity,
                                Utc::now().timestamp_millis(),
                            )
                        }
                        .await;
                        last = Some(Instant::now());
                        if let Err((status, _)) = result {
                            failures = (failures + 1).min(16);
                            eprintln!("Teams 后台采集未完成 ({status})");
                        } else {
                            failures = 0
                        }
                    }
                }
                Err((status, _)) => eprintln!("Teams 自动同步设置读取失败 ({status})"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}
