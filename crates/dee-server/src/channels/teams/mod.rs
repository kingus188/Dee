use super::graph::{
    DENIED, GRAPH, INVALID, Read, Session, Store, account, has_table, id, legacy, retry_ms, rows,
    text, timestamp,
};
use crate::{
    api::reply::{Reply, error},
    clock::now,
    state::App,
};
use reqwest::{Client, Url, redirect::Policy};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

mod access;
pub(crate) mod actions;
mod delivery;
mod messages;
mod reply;
pub(crate) mod self_chat;
#[cfg(test)]
mod tests;
pub(crate) mod tools;
pub(crate) mod triage;

// Serialize reads per account so a late response cannot undo a newer access denial.
static TEAMS: Mutex<Option<Session>> = Mutex::const_new(None);

pub async fn dispatch(app: &App, method: &str, url: &str, body: &Value) -> Option<Reply> {
    if let Some(reply) = delivery::dispatch(app, method, url, body).await {
        return Some(reply);
    }
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if let Some(reply) = triage::dispatch(app, method, path, body).await {
        return Some(reply);
    }
    match (method, path) {
        ("GET", "/api/teams/conversations" | "/api/teams/conversations/messages")
        | ("POST", "/api/teams/conversations/reply") => {}
        _ => return None,
    }
    let offline = env::var("PI_OFFLINE").as_deref() == Ok("1");
    let source = env::var_os("TEAMS_CONFIG_DIR")
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).join("teams-forward-config.json"));
    let data = app
        .locked()
        .path()
        .filter(|n| !n.is_empty())
        .map(|p| Path::new(p).with_file_name("agent.sqlite"))
        .unwrap_or_default();
    let store = Store {
        local: &app.db,
        legacy: &data,
    };
    let result = if path == "/api/teams/conversations/reply" {
        reply::submit(&store, body, offline, source.as_deref()).await
    } else {
        read(path, query, offline, source.as_deref(), &store).await
    };
    Some(result.map(|v| (200, v)).unwrap_or_else(|e| e))
}

async fn read(
    path: &str,
    query: &str,
    offline: bool,
    source: Option<&Path>,
    store: &Store<'_>,
) -> Read<Value> {
    let mut guard = TEAMS.lock().await;
    let Some(file) = source.filter(|_| !offline) else {
        *guard = None;
        return if path == "/api/teams/conversations" {
            Ok(
                json!({"available":false,"canSend":false,"items":[],"nextCursor":null,"fetchedAt":now()}),
            )
        } else {
            Err(error(503, "在线读取未连接"))
        };
    };
    let a = account(file)?;
    let identity = Sha256::digest(a.to_string()).into();
    let session = guard.get_or_insert_with(Session::default);
    if session.identity != identity {
        *session = Session {
            identity,
            ..Session::default()
        }
    }
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| error(503, "微软服务连接初始化失败"))?;
    let result = messages::page(session, &client, &a, path, query, store).await;
    if account(file)? != a {
        *guard = None;
        return Err(error(409, "账号配置已更改，请重新读取"));
    }
    result
}
