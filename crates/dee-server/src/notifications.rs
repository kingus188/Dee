use chrono::{DateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, sync::Arc, time::Duration};

mod delivery;
mod digest;
mod outbox;
mod schema;
#[cfg(test)]
mod tests;
pub use delivery::work;

type Sql<T> = rusqlite::Result<T>;
type Reply = (u16, Value);

struct Config {
    url: String,
    mode: &'static str,
    kind: &'static str,
    target: String,
}
impl Config {
    fn configured() -> Self {
        let mode = if env::var("PI_OFFLINE").as_deref() == Ok("1") {
            "off"
        } else {
            match env::var("NOTIFY_MODE").as_deref() {
                Ok("all") => "all",
                Ok("off") => "off",
                _ => "errors",
            }
        };
        let kind = match env::var("NOTIFY_WEBHOOK_KIND").as_deref() {
            Ok("feishu") => "feishu",
            Ok("generic" | "") | Err(_) => "generic",
            _ => "invalid",
        };
        Self::new(
            env::var("NOTIFY_WEBHOOK_URL").unwrap_or_default(),
            mode,
            kind,
        )
    }
    fn new(url: String, mode: &'static str, kind: &'static str) -> Self {
        let target = format!("{:x}", Sha256::digest(json!([url, kind]).to_string()));
        Self {
            url,
            mode,
            kind,
            target,
        }
    }
    fn enabled(&self) -> bool {
        self.mode != "off"
            && self.kind != "invalid"
            && reqwest::Url::parse(&self.url)
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
    }
}

pub fn init(db: &Connection) -> Sql<()> {
    schema::install(db, &Config::configured())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Quiet {
    enabled: bool,
    start: String,
    end: String,
    time_zone: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DigestSettings {
    enabled: bool,
    window_seconds: i64,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attention {
    enabled: bool,
    max_per_hour: i64,
    cooldown_seconds: i64,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preferences {
    quiet_hours: Quiet,
    webhook_digest: DigestSettings,
    webhook_attention: Attention,
}

const FIELDS: [(&str, &str); 3] = [
    ("quiet-hours", "quietHours"),
    ("webhook-digest", "webhookDigest"),
    ("webhook-attention", "webhookAttention"),
];

impl Preferences {
    fn parse(value: Value) -> Option<Self> {
        let p: Self = serde_json::from_value(value).ok()?;
        let q = &p.quiet_hours;
        let valid = |s: &str| {
            NaiveTime::parse_from_str(s, "%H:%M").is_ok_and(|t| t.format("%H:%M").to_string() == s)
        };
        (valid(&q.start)
            && valid(&q.end)
            && q.start != q.end
            && q.time_zone.len() <= 100
            && q.time_zone.parse::<Tz>().is_ok()
            && (10..=3600).contains(&p.webhook_digest.window_seconds)
            && (1..=60).contains(&p.webhook_attention.max_per_hour)
            && (0..=3600).contains(&p.webhook_attention.cooldown_seconds))
        .then_some(p)
    }

    fn load(db: &Connection) -> Sql<Self> {
        let mut v = json!({"quietHours":{"enabled":false,"start":"22:00","end":"08:00","timeZone":"Asia/Shanghai"},
            "webhookDigest":{"enabled":false,"windowSeconds":60},
            "webhookAttention":{"enabled":false,"maxPerHour":6,"cooldownSeconds":300}});
        let mut q = db.prepare("SELECT value FROM notification_preferences WHERE key=?")?;
        for (key, field) in FIELDS {
            if let Some(raw) = q.query_row([key], |r| r.get::<_, String>(0)).optional()? {
                v[field] = serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
            }
        }
        Self::parse(v).ok_or(rusqlite::Error::InvalidQuery)
    }
}

impl Quiet {
    fn release(&self, at: i64) -> Sql<i64> {
        if !self.enabled {
            return Ok(at);
        }
        let zone: Tz = self
            .time_zone
            .parse()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut candidate = at;
        // Walk real minutes through gaps and folds in local time.
        for _ in 0..=2880 {
            let instant =
                DateTime::from_timestamp_millis(candidate).ok_or(rusqlite::Error::InvalidQuery)?;
            let time = instant.with_timezone(&zone).format("%H:%M").to_string();
            let inside = if self.start < self.end {
                time >= self.start && time < self.end
            } else {
                time >= self.start || time < self.end
            };
            if !inside {
                return Ok(candidate);
            }
            candidate = candidate.div_euclid(60000) * 60000 + 60000;
        }
        Err(rusqlite::Error::InvalidQuery)
    }
}

fn error(code: u16, message: &str) -> Reply {
    (code, json!({"error":message}))
}

fn handle(
    db: &Connection,
    c: &Config,
    method: &str,
    path: &str,
    query: &str,
    b: &Value,
    now: i64,
) -> Sql<Reply> {
    let post = method == "POST";
    let tx = Transaction::new_unchecked(
        db,
        if post || path.is_empty() {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        },
    )?;
    let reply = match path {
        "/reads" => {
            if post {
                let (Some(read), Some(keys)) = (b["read"].as_bool(), b["keys"].as_array()) else {
                    return Ok(error(400, "阅读标记无效"));
                };
                if keys.len() > 500 {
                    return Ok(error(400, "阅读标记超过上限"));
                }
                let mut seen = std::collections::HashSet::new();
                for key in keys {
                    let Some(k) = key.as_str().filter(|k| {
                        !k.trim().is_empty()
                            && k.encode_utf16().count() <= 1024
                            && !k.bytes().any(|x| x < 32 || x == 127)
                    }) else {
                        return Ok(error(400, "阅读标记无效"));
                    };
                    if seen.insert(k) {
                        tx.execute(
                            "DELETE FROM notification_read_marks WHERE version_key=?",
                            [k],
                        )?;
                        if read {
                            tx.execute(
                                "INSERT INTO notification_read_marks(version_key) VALUES(?)",
                                [k],
                            )?;
                        }
                    }
                }
                tx.execute("DELETE FROM notification_read_marks WHERE sequence NOT IN (SELECT sequence FROM notification_read_marks ORDER BY sequence DESC LIMIT 500)",[])?;
            }
            let keys = tx
                .prepare("SELECT version_key FROM notification_read_marks ORDER BY sequence")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Sql<Vec<_>>>()?;
            (200, json!({"keys":keys}))
        }
        "/preferences" => {
            let mut v = json!(Preferences::load(&tx)?);
            if post {
                for (_, field) in FIELDS {
                    if field == "quietHours" || b.get(field).is_some() {
                        v[field] = b[field].clone()
                    }
                }
                let Some(p) = Preferences::parse(v) else {
                    return Ok(error(400, "免打扰时间、时区或 Webhook 设置无效"));
                };
                v = json!(p);
                for (key, field) in FIELDS {
                    tx.execute("INSERT INTO notification_preferences(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,v[field].to_string()])?;
                }
            }
            (200, v)
        }
        "/retry" => {
            let Some(id) = b["id"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 512)
            else {
                return Ok(error(400, "通知事件 ID 无效"));
            };
            if !c.enabled() {
                return Ok(error(409, "离线或未启用通知投递"));
            }
            outbox::retry(&tx, c, id, now)?
        }
        _ => {
            let pairs = url::form_urlencoded::parse(query.as_bytes());
            let status = pairs
                .into_iter()
                .find(|(k, _)| k == "status")
                .map(|(_, v)| v.into_owned());
            if !matches!(
                status.as_deref(),
                None | Some("pending" | "sent" | "failed" | "cancelled")
            ) {
                return Ok(error(400, "通知状态无效"));
            }
            let items = outbox::list(&tx, c, status.as_deref(), now)?;
            (
                200,
                json!({"enabled":c.enabled(),"mode":c.mode,"kind":c.kind,"items":items}),
            )
        }
    };
    tx.commit()?;
    Ok(reply)
}

pub fn dispatch(db: &Connection, method: &str, url: &str, b: &Value) -> Option<Reply> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let path = path.strip_prefix("/api/notifications")?;
    match (method, path) {
        ("GET", "") | ("GET" | "POST", "/reads" | "/preferences") | ("POST", "/retry") => {}
        _ => return None,
    }
    Some(
        handle(
            db,
            &Config::configured(),
            method,
            path,
            query,
            b,
            Utc::now().timestamp_millis(),
        )
        .unwrap_or_else(|_| error(500, "通知存储操作失败")),
    )
}
