use crate::{Result, valid_id};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use reqwest::{Client, RequestBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;
use uuid::Uuid;

pub const AUTH: &str = "https://ilinkai.weixin.qq.com";

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub bot_token: String,
    pub base_url: String,
    pub ilink_bot_id: String,
    pub ilink_user_id: String,
    #[serde(default)]
    created_at: String,
}

fn origin(raw: &str) -> Result<()> {
    let url = Url::parse(raw).map_err(|_| "invalid iLink URL")?;
    #[cfg(test)]
    if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") {
        return Ok(());
    }
    if url.scheme() != "https"
        || url.port().is_some()
        || raw.contains(['@', '?', '#', '\\'])
        || url.path() != "/"
        || !url
            .host_str()
            .is_some_and(|h| h.ends_with(".weixin.qq.com") || h.ends_with(".wechat.com"))
    {
        return Err("untrusted iLink host");
    }
    Ok(())
}

impl Session {
    pub fn validate(&self) -> Result<()> {
        if self.bot_token.is_empty()
            || !self.bot_token.bytes().all(|b| b.is_ascii_graphic())
            || !valid_id(&self.ilink_bot_id)
            || !valid_id(&self.ilink_user_id)
        {
            return Err("incomplete iLink session");
        }
        origin(&self.base_url)
    }

    pub fn post(&self, http: &Client, method: &str, mut payload: Value) -> RequestBuilder {
        let base = self.base_url.trim_end_matches('/');
        payload["base_info"] = json!({"channel_version":"2.1.7"});
        headers(http.post(format!("{base}/ilink/bot/{method}")))
            .header("AuthorizationType", "ilink_bot_token")
            .bearer_auth(&self.bot_token)
            .json(&payload)
    }
}

fn headers(req: RequestBuilder) -> RequestBuilder {
    let uin = Uuid::new_v4().as_fields().0;
    req.header("iLink-App-Id", "bot")
        .header("iLink-App-ClientVersion", "131335")
        .header("X-WECHAT-UIN", STANDARD.encode(uin.to_string()))
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Expired,
    Rejected,
    Unknown,
}

pub async fn request(req: RequestBuilder) -> std::result::Result<Value, Failure> {
    use Failure::*;
    let mut response = req
        .send()
        .await
        .map_err(|e| if e.is_connect() { Rejected } else { Unknown })?;
    if response.status() != 200 {
        return Err(Rejected);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Unknown)? {
        if body.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(Unknown);
        }
        body.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| Unknown)?;
    if !value.is_object() {
        return Err(Unknown);
    }
    let codes = [value.get("ret"), value.get("errcode")];
    if codes.iter().flatten().any(|v| v.as_i64() == Some(-14)) {
        return Err(Expired);
    }
    for code in codes.into_iter().flatten() {
        if code.as_i64().ok_or(Unknown)? != 0 {
            return Err(Rejected);
        }
    }
    Ok(value)
}

pub async fn login(
    http: &Client,
    auth: &str,
    mut show: impl FnMut(&str) -> Result<()>,
) -> Result<Session> {
    origin(auth)?;
    for _ in 0..3 {
        let qr = request(
            headers(http.post(format!("{auth}/ilink/bot/get_bot_qrcode?bot_type=3")))
                .header("AuthorizationType", "ilink_bot_token")
                .json(&json!({"local_token_list":[]})),
        )
        .await
        .map_err(|_| "cannot request QR code")?;
        let id = field(&qr, "qrcode")?;
        show(field(&qr, "qrcode_img_content")?)?;
        let mut host = auth.to_owned();
        let mut redirects = 0;
        for attempt in 0..180 {
            if attempt > 0 {
                sleep(Duration::from_secs(1)).await;
            }
            let req = http
                .get(format!("{host}/ilink/bot/get_qrcode_status"))
                .query(&[("qrcode", id)]);
            let status = match request(headers(req)).await {
                Ok(s) => s,
                Err(Failure::Unknown) => continue,
                Err(_) => return Err("QR status rejected"),
            };
            match field(&status, "status")? {
                "wait" | "scaned" => continue,
                "expired" => break,
                "scaned_but_redirect" if redirects < 3 => {
                    let dest = field(&status, "redirect_host")?.trim_end_matches('/');
                    host = if dest.contains("://") {
                        dest.to_owned()
                    } else {
                        format!("https://{dest}")
                    };
                    origin(&host)?;
                    redirects += 1;
                }
                "confirmed" => {
                    let session = Session {
                        base_url: field(&status, "baseurl")?.trim_end_matches('/').to_owned(),
                        bot_token: field(&status, "bot_token")?.into(),
                        ilink_bot_id: field(&status, "ilink_bot_id")?.into(),
                        ilink_user_id: field(&status, "ilink_user_id")?.into(),
                        created_at: Utc::now().to_rfc3339(),
                    };
                    session.validate()?;
                    return Ok(session);
                }
                _ => return Err("unexpected QR status"),
            }
        }
    }
    Err("QR login expired")
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("incomplete iLink response")
}
