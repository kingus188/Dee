//! Microsoft Graph views and manually submitted Teams replies.
use crate::chat::{App, Reply, error, now};
use reqwest::{Client, Url, redirect::Policy};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

mod access;
mod delivery;
pub(crate) mod mail;
mod reply;
pub(crate) mod self_chat;
mod teams;
pub(crate) mod teams_actions;
pub(crate) mod teams_tools;
#[cfg(test)]
mod tests;
pub(crate) mod triage;

type Read<T> = Result<T, Reply>;
const GRAPH: &str = "https://graph.microsoft.com/v1.0";
const INVALID: &str = "微软服务返回的数据格式无效";
const DENIED: &str = "当前账号或来源不可用，请核对授权";

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn id(v: &Value) -> Read<&str> {
    let s = text(v);
    if s.is_empty() || s.len() > 1024 || matches!(s, "." | "..") || s.chars().any(char::is_control)
    {
        return Err(error(502, INVALID));
    }
    Ok(s)
}

fn timestamp(v: &Value) -> Read<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(text(v)).map_err(|_| error(502, INVALID))
}

fn rows(page: &Value) -> Read<&Vec<Value>> {
    page["value"].as_array().ok_or_else(|| error(502, INVALID))
}

fn account(path: &Path) -> Read<Value> {
    let invalid = || error(409, "微软账号配置无效，请检查服务端账号配置文件");
    let data = fs::read(path).map_err(|_| invalid())?;
    let mut config: Value = serde_json::from_slice(&data).map_err(|_| invalid())?;
    let a = config.get_mut("account").ok_or_else(invalid)?.take();
    if ["tenantId", "clientId"]
        .iter()
        .any(|k| uuid::Uuid::parse_str(text(&a[k])).is_err())
        || text(&a["username"]).trim().is_empty()
        || text(&a["password"]).is_empty()
    {
        return Err(invalid());
    }
    Ok(a)
}

fn legacy(path: &Path) -> Read<Option<Connection>> {
    let failed = |_| error(503, "无法核对历史授权状态");
    if !path
        .try_exists()
        .map_err(|_| error(503, "无法核对历史授权状态"))?
    {
        return Ok(None);
    }
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map(Some)
        .map_err(failed)
}

fn has_table(db: &Connection, name: &str) -> Read<bool> {
    db.table_exists(None, name).map_err(crate::chat::failure)
}

#[derive(Default)]
struct Session {
    identity: [u8; 32],
    access: String,
    expires: Option<Instant>,
    blocked: bool,
}

struct Store<'a> {
    local: &'a std::sync::Mutex<Connection>,
    legacy: &'a Path,
}

impl Store<'_> {
    fn lock(&self) -> Read<std::sync::MutexGuard<'_, Connection>> {
        self.local
            .lock()
            .map_err(|_| error(503, "无法核对 Teams 存储状态"))
    }
}

// Serialize reads per account so a late response cannot undo a newer access denial.
static TEAMS: Mutex<Option<Session>> = Mutex::const_new(None);

impl Session {
    async fn authenticate(&mut self, client: &Client, a: &Value, scope: &str) -> Read<()> {
        if self.blocked {
            return Err(error(403, DENIED));
        }
        if self.expires.is_some_and(|until| until > Instant::now()) {
            return Ok(());
        }
        let response = client
            .post(format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                text(&a["tenantId"])
            ))
            .form(&[
                ("client_id", text(&a["clientId"])),
                ("scope", &format!("https://graph.microsoft.com/{scope}")),
                ("grant_type", "password"),
                ("username", text(&a["username"])),
                ("password", text(&a["password"])),
            ])
            .send()
            .await
            .map_err(|_| error(503, "微软登录服务暂时不可用"))?;
        if !response.status().is_success() {
            if matches!(response.status().as_u16(), 400 | 401 | 403) {
                self.blocked = true;
                return Err(error(403, DENIED));
            }
            return Err(error(503, "微软登录服务暂时不可用"));
        }
        let data: Value = response.json().await.map_err(|_| error(502, INVALID))?;
        let ttl = data["expires_in"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| error(502, INVALID))?;
        let access = text(&data["access_token"]);
        if access.is_empty() {
            return Err(error(502, INVALID));
        }
        self.access = access.to_owned();
        self.expires =
            Some(Instant::now() + Duration::from_secs(ttl.min(3600).saturating_sub(120)));
        Ok(())
    }

    async fn get(&mut self, client: &Client, url: Url, store: &Store<'_>) -> Read<Value> {
        self.graph(client, url, store, None)
            .await?
            .json()
            .await
            .map_err(|_| error(502, INVALID))
    }

    async fn graph(
        &mut self,
        client: &Client,
        url: Url,
        store: &Store<'_>,
        search: Option<&Value>,
    ) -> Read<reqwest::Response> {
        if url.scheme() != "https"
            || url.host_str() != Some("graph.microsoft.com")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !url.path().starts_with("/v1.0/")
        {
            return Err(error(400, "Graph 地址无效"));
        }
        teams::throttle(&*store.lock()?, chrono::Utc::now().timestamp_millis(), None)?;
        let content = url.path().ends_with("/content");
        let request = match search {
            Some(body) if url.as_str() == "https://graph.microsoft.com/v1.0/search/query" => {
                client.post(url).json(body)
            }
            Some(_) => return Err(error(400, "Graph 搜索地址无效")),
            None => client.get(url),
        };
        let response = request
            .bearer_auth(&self.access)
            .send()
            .await
            .map_err(|_| error(503, "微软服务暂时无法读取"))?;
        match response.status().as_u16() {
            200 => Ok(response),
            302 if content => Ok(response),
            401 => {
                self.access.clear();
                self.expires = None;
                Err(error(401, DENIED))
            }
            code @ (403 | 404) => Err(error(code, DENIED)),
            429 | 503 => {
                let at = chrono::Utc::now().timestamp_millis();
                let delay = teams::retry_ms(
                    response
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok()),
                    at,
                );
                teams::throttle(&*store.lock()?, at, Some(at.saturating_add(delay)))?;
                Err(error(429, "微软服务请求频繁，请稍后重试"))
            }
            _ => Err(error(503, "微软服务暂时无法读取")),
        }
    }
}

pub async fn dispatch(app: &App, method: &str, url: &str, body: &Value) -> Option<Reply> {
    if let Some(reply) = mail::dispatch(app, method, url, body).await {
        return Some(reply);
    }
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
    let result = teams::page(session, &client, &a, path, query, store).await;
    if account(file)? != a {
        *guard = None;
        return Err(error(409, "账号配置已更改，请重新读取"));
    }
    result
}
