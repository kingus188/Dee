use super::*;
use crate::config::env_value;
use dee_protocol::wechat_settings::WechatSettings;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Config {
    pub enabled: bool,
    pub send_url: String,
    pub webhook_key: String,
    pub send_token: String,
}

fn load(db: &Connection, boot: bool) -> Result<Config> {
    let query = if boot {
        "SELECT config FROM wechat_boot"
    } else {
        "SELECT config FROM app_wechat_settings WHERE id=1"
    };
    let row: Option<String> = db.query_row(query, [], |r| r.get(0)).optional()?;
    if let Some(raw) = row {
        return serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery);
    }
    let mut url = env_value("WECHAT_SEND_URL");
    if url.is_empty() {
        url = "http://127.0.0.1:18790/v1/send".into();
    } else if endpoint(&url).is_none() {
        // Never echo a malformed environment URL (possibly containing credentials).
        url.clear();
    }
    Ok(Config {
        enabled: env_value("WECHAT_ENABLED") == "1",
        send_url: url,
        webhook_key: String::new(),
        send_token: String::new(),
    })
}

// Pin localhost to loopback, including for settings restored from disk.
pub(super) fn endpoint(raw: &str) -> Option<Url> {
    if raw.len() > 2048 || raw.contains(['@', '\\', '?', '#']) || raw.chars().any(char::is_control)
    {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "http" || url.port() == Some(0) {
        return None;
    }
    match url.host_str()? {
        "localhost" => url.set_host(Some("127.0.0.1")).ok()?,
        "127.0.0.1" | "[::1]" => (),
        _ => return None,
    }
    Some(url)
}

fn env_tokens() -> (String, String) {
    (
        env_value("WECHAT_WEBHOOK_KEY"),
        env_value("WECHAT_SEND_TOKEN"),
    )
}

pub(super) fn active(db: &Connection) -> Result<Option<Config>> {
    Ok(runtime(
        load(db, true)?,
        env_value("PI_OFFLINE") == "1",
        env_tokens,
    ))
}

pub(super) fn runtime(
    mut cfg: Config,
    offline: bool,
    tokens: impl FnOnce() -> (String, String),
) -> Option<Config> {
    if offline || !cfg.enabled {
        return None;
    }
    // Runtime environment credentials never become database values or API results.
    if cfg.webhook_key.is_empty() && cfg.send_token.is_empty() {
        (cfg.webhook_key, cfg.send_token) = tokens();
    }
    let valid =
        |s: &str| !s.is_empty() && s.len() <= 8192 && s.bytes().all(|b| b.is_ascii_graphic());
    if !valid(&cfg.webhook_key) || !valid(&cfg.send_token) || cfg.webhook_key == cfg.send_token {
        return None;
    }
    cfg.send_url = endpoint(&cfg.send_url)?.into();
    Some(cfg)
}

pub(super) fn edit(db: &Connection, update: Option<&Value>) -> Result<Reply> {
    let mut saved = load(db, false)?;
    if let Some(body) = update {
        let Some(enabled) = body["enabled"].as_bool() else {
            return Ok(error(400, "enabled 格式不正确"));
        };
        let url = body["sendUrl"].as_str().unwrap_or_default().trim();
        if endpoint(url).is_none() {
            return Ok(error(
                400,
                "发送地址只能是本机 HTTP 地址，不能包含账号、密码、查询参数或片段",
            ));
        }
        if body.get("regenerate").is_some_and(|v| !v.is_boolean()) {
            return Ok(error(400, "regenerate 格式不正确"));
        }
        saved.enabled = enabled;
        saved.send_url = url.to_owned();
        if body["regenerate"] == true
            || (saved.webhook_key.is_empty() && env_tokens() == (String::new(), String::new()))
        {
            let token = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            saved.webhook_key = token();
            saved.send_token = token();
        }
        db.execute(
            "INSERT INTO app_wechat_settings(id,config) VALUES(1,?)
            ON CONFLICT(id) DO UPDATE SET config=excluded.config",
            [json!(saved).to_string()],
        )?;
    }
    let view = WechatSettings {
        restart_required: saved != load(db, true)?,
        enabled: saved.enabled,
        send_url: saved.send_url,
        webhook_key: saved.webhook_key,
        send_token: saved.send_token,
    };
    Ok((200, json!(view)))
}
