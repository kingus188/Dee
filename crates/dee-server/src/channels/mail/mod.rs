use super::graph::{
    DENIED, GRAPH, INVALID, Read, account, has_table, id, legacy, rows, text, timestamp,
};
use crate::api::reply::failure;
use crate::{
    api::reply::{Reply, error},
    clock::now,
    state::App,
};
use chrono::Utc;
use reqwest::{Client, Url, redirect::Policy};
use rusqlite::params;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use store::State;

mod auth;
mod delivery;
mod model;
mod store;
mod sync;
pub(crate) use model::{tool, tools};
#[cfg(test)]
mod tests;

fn ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn fingerprint(a: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            json!([
                text(&a["tenantId"]).to_lowercase(),
                text(&a["clientId"]).to_lowercase(),
                text(&a["username"]).trim().to_lowercase()
            ])
            .to_string()
        )
    )
}

// An explicitly disconnected mailbox or a failed saved login must not be revived by a file.
pub(super) fn allowed(legacy: Option<&Connection>, a: &Value) -> Read<()> {
    let Some(db) = legacy else { return Ok(()) };
    if !has_table(db, "outlook_state")? {
        return Ok(());
    }
    let key = fingerprint(a);
    let allowed = db
        .query_row(
            "SELECT COALESCE(json_extract(value,'$.settings.enabled')=1
        AND json_extract(value,'$.settings.authMode')='account'
        AND json_extract(value,'$.accountKey')=?
        AND COALESCE(json_extract(value,'$.accountLoginBlocked'),0)=0,0)
        FROM outlook_state WHERE id=1",
            [key],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .map_err(crate::api::reply::failure)?;
    if allowed == Some(false) {
        return Err(error(403, DENIED));
    }
    Ok(())
}

#[test]
fn inbox_is_preview_only_and_rejects_invalid_dates() {
    let mut v = json!({"id":"1","receivedDateTime":"2026-12-10T01:00:00+01:00","from":{"emailAddress":{"name":"A"}},
        "bodyPreview":"hello","body":{"content":"private"},"isRead":true,"hasAttachments":false});
    let item = sync::summary(&v, &Value::Null).unwrap();
    assert_eq!(item["receivedAt"], "2026-12-10T00:00:00.000Z");
    assert_eq!(item["preview"], "hello");
    assert!(!item.to_string().contains("private"));
    v["receivedDateTime"] = json!("tomorrow");
    assert_eq!(sync::summary(&v, &Value::Null).unwrap_err().0, 502);
}

// One process serves one mailbox. Never hold the SQLite mutex across network I/O.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn offline() -> bool {
    env::var("PI_OFFLINE").as_deref() == Ok("1")
}
fn source() -> Option<PathBuf> {
    env::var_os("MAIL_ACCOUNT_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn should_run(s: &State, path: &str, file: Option<&Path>, at: i64) -> Read<bool> {
    let manual = path == "/api/mail/login-account";
    let device = path == "/api/mail/login";
    let tick = path.is_empty();
    let bootstrap = s.revision == 0 && file.is_some_and(Path::is_file);
    if manual {
        if s.login_after > at {
            return Err(error(429, "账号登录后请至少等待一分钟再重试"));
        }
        if file.is_none() {
            return Err(error(409, "未指定已有账号配置，请使用微软交互登录"));
        }
    } else if !device {
        if !s.settings.enabled && !bootstrap {
            return Ok(false);
        }
        if let Some(login) = &s.login {
            if !tick || login.next_poll.min(login.expires_at) > at {
                return Ok(false);
            }
        } else {
            if tick && (s.next_sync > at || s.retry_until > at) {
                return Ok(false);
            }
            if s.retry_until > at {
                return Err(error(429, "Outlook 正在等待重试，请稍后查询缓存"));
            }
            if !bootstrap
                && s.tokens.is_none()
                && (s.settings.auth_mode != "account" || s.account_login_blocked)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

async fn run(app: &App, path: &str, file: Option<&Path>) -> Read<()> {
    let _guard = RUNNING
        .try_lock()
        .map_err(|_| error(409, "邮件操作正在进行，请稍后重试"))?;
    let mut s = State::load(&app.locked())?;
    if !should_run(&s, path, file, ms())? {
        return Ok(());
    }
    let manual = path == "/api/mail/login-account";
    let device = path == "/api/mail/login";
    let bootstrap = s.revision == 0 && file.is_some_and(Path::is_file);
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| error(503, "微软服务连接初始化失败"))?;
    let job = async {
        if device {
            return s.begin(app, &client).await;
        }
        if !manual && s.login.is_some() {
            s.poll(&client).await?;
            return s.persist(&app.locked());
        }
        let source = if bootstrap || manual || s.settings.auth_mode == "account" {
            let f = file.ok_or_else(|| error(409, "请检查本机账号配置或重新登录"))?;
            s.prepare(app, &client, f, manual).await?;
            if manual {
                return Ok(());
            }
            Some(f)
        } else {
            None
        };
        s.sync(app, &client, source).await
    }
    .await;
    if let Err((code, v)) = &job
        && *code != 500
    {
        s.error = text(&v["error"]).into();
        s.next_sync = ms() + 60_000;
        s.persist(&app.locked())?;
    }
    job
}

async fn handle(
    app: &App,
    method: &str,
    path: &str,
    query: &str,
    b: &Value,
    offline: bool,
    file: Option<&Path>,
) -> Read<Value> {
    match path {
        "/api/mail/notices" | "/api/mail/delivery" | "/api/mail/delivery/ack" => {
            return delivery::handle(&app.locked(), path, query, b, ms());
        }
        "/api/settings/mail" if method == "POST" => {
            let db = app.locked();
            State::load(&db)?.configure(&db, b)?;
        }
        "/api/mail/disconnect" => {
            let db = app.locked();
            let mut s = State::load(&db)?;
            s.settings.enabled = false;
            s.settings.auth_mode = "device".into();
            s.reset(&db, false)?;
        }
        "/api/mail/refresh" if offline => return Err(error(503, "离线模式禁止连接 Outlook")),
        "/api/mail/login" | "/api/mail/login-account" if offline => {
            return Err(error(409, "离线模式禁止连接 Outlook"));
        }
        "/api/mail/login" | "/api/mail/login-account" | "/api/mail/refresh" if !offline => {
            run(app, path, file).await?
        }
        _ => {}
    }
    let db = app.locked();
    let workspace = path == "/api/workspace/mail";
    let status = State::load(&db)?.status(offline, file.is_some_and(Path::is_file), workspace);
    if workspace {
        Ok(json!({"status":status,"messages":store::recent(&db)?}))
    } else {
        Ok(status)
    }
}

pub(crate) async fn dispatch(
    app: &crate::state::App,
    method: &str,
    path: &str,
    b: &Value,
) -> Option<crate::api::reply::Reply> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    match (method, path) {
        ("GET", "/api/settings/mail" | "/api/workspace/mail" | "/api/mail/notices")
        | (
            "POST",
            "/api/settings/mail"
            | "/api/mail/login"
            | "/api/mail/login-account"
            | "/api/mail/disconnect"
            | "/api/mail/refresh"
            | "/api/mail/delivery"
            | "/api/mail/delivery/ack",
        ) => {}
        _ => return None,
    }
    Some(
        match handle(app, method, path, query, b, offline(), source().as_deref()).await {
            Ok(data) => (200, data),
            Err(reply) => reply,
        },
    )
}

pub(crate) async fn work(app: std::sync::Arc<crate::state::App>) {
    if offline() {
        return;
    }
    let source = source();
    let mut action = "/api/mail/refresh";
    loop {
        // Network errors are persisted for Settings. Back off on local storage failures too.
        let result = run(&app, action, source.as_deref()).await;
        action = "";
        let delay = if matches!(result, Err((500, _))) {
            60
        } else {
            1
        };
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}
