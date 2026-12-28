use crate::api::reply::{Reply, error, failure};
use regex::Regex;
use reqwest::{Client, Url};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

pub(super) type Read<T> = Result<T, Reply>;
pub(super) const GRAPH: &str = "https://graph.microsoft.com/v1.0";
pub(super) const INVALID: &str = "微软服务返回的数据格式无效";
pub(super) const DENIED: &str = "当前账号或来源不可用，请核对授权";

pub(super) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

pub(super) fn id(v: &Value) -> Read<&str> {
    let s = text(v);
    if s.is_empty() || s.len() > 1024 || matches!(s, "." | "..") || s.chars().any(char::is_control)
    {
        return Err(error(502, INVALID));
    }
    Ok(s)
}

pub(super) fn timestamp(v: &Value) -> Read<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(text(v)).map_err(|_| error(502, INVALID))
}

pub(super) fn rows(page: &Value) -> Read<&Vec<Value>> {
    page["value"].as_array().ok_or_else(|| error(502, INVALID))
}

pub(super) fn account(path: &Path) -> Read<Value> {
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

pub(super) fn legacy(path: &Path) -> Read<Option<Connection>> {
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

pub(super) fn has_table(db: &Connection, name: &str) -> Read<bool> {
    db.table_exists(None, name)
        .map_err(crate::api::reply::failure)
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) identity: [u8; 32],
    pub(super) access: String,
    pub(super) expires: Option<Instant>,
    pub(super) blocked: bool,
}

pub(super) struct Store<'a> {
    pub(super) local: &'a std::sync::Mutex<Connection>,
    pub(super) legacy: &'a Path,
}

impl Store<'_> {
    pub(super) fn lock(&self) -> Read<std::sync::MutexGuard<'_, Connection>> {
        self.local
            .lock()
            .map_err(|_| error(503, "无法核对 Teams 存储状态"))
    }
}

impl Session {
    pub(super) async fn authenticate(
        &mut self,
        client: &Client,
        a: &Value,
        scope: &str,
    ) -> Read<()> {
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

    pub(super) async fn get(
        &mut self,
        client: &Client,
        url: Url,
        store: &Store<'_>,
    ) -> Read<Value> {
        self.graph(client, url, store, None)
            .await?
            .json()
            .await
            .map_err(|_| error(502, INVALID))
    }

    pub(super) async fn graph(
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
        throttle(&*store.lock()?, chrono::Utc::now().timestamp_millis(), None)?;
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
                let delay = retry_ms(
                    response
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok()),
                    at,
                );
                throttle(&*store.lock()?, at, Some(at.saturating_add(delay)))?;
                Err(error(429, "微软服务请求频繁，请稍后重试"))
            }
            _ => Err(error(503, "微软服务暂时无法读取")),
        }
    }
}

pub(super) fn retry_ms(header: Option<&str>, now: i64) -> i64 {
    let Some(value) = header else { return 60_000 };
    static SECONDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?$").unwrap());
    if SECONDS.is_match(value) {
        return value
            .parse::<f64>()
            .ok()
            .map(|n| n * 1000.0)
            .filter(|n| n.is_finite())
            .map_or(60_000, |ms| (ms.ceil() as i64).max(1000));
    }
    chrono::DateTime::parse_from_rfc2822(value).map_or(60_000, |date| {
        date.timestamp_millis().saturating_sub(now).max(1000)
    })
}

pub(super) fn throttle(db: &Connection, now: i64, until: Option<i64>) -> Read<()> {
    if let Some(until) = until {
        db.execute("INSERT INTO teams_archive_meta VALUES('retry_after',?)
            ON CONFLICT(key) DO UPDATE SET value=max(CAST(value AS INTEGER),CAST(excluded.value AS INTEGER))",
            [until]).map_err(failure)?;
    }
    let retry = db
        .query_row(
            "SELECT value FROM teams_archive_meta WHERE key='retry_after'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(failure)?;
    if let Some(at) = retry
        && now
            < at.parse::<i64>()
                .map_err(|_| error(503, "Teams 限流状态无效"))?
    {
        return Err(error(429, "微软服务请求频繁，请等待 Retry-After 后重试"));
    }
    Ok(())
}
