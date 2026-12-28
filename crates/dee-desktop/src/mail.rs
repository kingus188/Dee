//! A single consumer per desktop process, including while the window is hidden.
use crate::{DesktopEvent, credentials, policy};
use reqwest::{
    Client, StatusCode,
    header::{COOKIE, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tao::event_loop::EventLoopProxy;
use tokio::{
    runtime::{Builder, Runtime},
    sync::oneshot,
    time::{self, timeout},
};
use url::Url;
use uuid::Uuid;
use wry::cookie::Cookie;

mod native;
#[cfg(test)]
mod tests;

const CLAIM: &str = "/api/mail/delivery";
const ACK: &str = "/api/mail/delivery/ack";
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Authorization,
    Unavailable,
    Timeout,
    Presentation,
}
use Failure::*;
type Result<T> = std::result::Result<T, Failure>;

pub fn session(view: &wry::WebView, root: &Url) -> Result<Option<HeaderValue>> {
    if !view
        .url()
        .is_ok_and(|url| policy::allows_navigation(root, &url))
    {
        return Err(Authorization);
    }
    session_cookie(root, view.cookies().map_err(|_| Unavailable)?)
}

// The server issues this host-only cookie from authenticated GET /api/info.
// Never copy the rest of the browser jar or expose an HttpOnly value to JS.
fn session_cookie(root: &Url, cookies: Vec<Cookie<'static>>) -> Result<Option<HeaderValue>> {
    let host = root.host_str().ok_or(Authorization)?;
    let mut session = None;
    for cookie in cookies {
        if cookie.name() != credentials::SESSION
            || cookie.domain() != Some(host)
            || cookie.path() != Some("/")
            || cookie.http_only() != Some(true)
            || cookie.secure() != Some(true)
            || root.scheme() != "https"
        {
            continue;
        }
        let value = cookie.value();
        if session.is_some() || !credentials::valid_session(&cookie) {
            return Err(Authorization);
        }
        let mut header = HeaderValue::from_str(&format!("{}={value}", cookie.name()))
            .map_err(|_| Authorization)?;
        header.set_sensitive(true);
        session = Some(header);
    }
    Ok(session)
}

pub fn label(status: Result<()>) -> &'static str {
    match status {
        Ok(()) => "邮件提醒：已连接",
        Err(Authorization) => "邮件提醒：认证失败，请在 Dee 菜单中登录 HTTPS 服务器",
        Err(Timeout) => "邮件提醒：连接超时，正在自动重试",
        Err(Unavailable) => "邮件提醒：连接中断，正在自动重试",
        Err(Presentation) => "邮件提醒：系统通知不可用，请使用网页提醒",
    }
}

pub fn publish(view: &wry::WebView, root: &Url, status: &str) {
    if view
        .url()
        .is_ok_and(|url| policy::allows_navigation(root, &url))
        && view
            .evaluate_script(&format!("window.__deeMailStatus?.({})", json!(status)))
            .is_err()
    {
        eprintln!("未能更新邮件提醒状态");
    }
}

pub fn start(root: Url, proxy: EventLoopProxy<DesktopEvent>) -> io::Result<Runtime> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let mut inbox = Inbox::new(root).map_err(|_| io::Error::other("邮件提醒初始化失败"))?;
    runtime.spawn(async move {
        let mut timer = time::interval(Duration::from_secs(15));
        timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut last = None;
        loop {
            timer.tick().await;
            let status = timeout(DEADLINE, async {
                let cookie = if inbox.root.scheme() == "https" {
                    let (send, receive) = oneshot::channel();
                    proxy
                        .send_event(DesktopEvent::MailSession(send))
                        .map_err(|_| Unavailable)?;
                    receive.await.map_err(|_| Unavailable)??
                } else {
                    None
                };
                inbox.poll(cookie.as_ref(), native::show).await
            })
            .await
            .unwrap_or(Err(Timeout));
            if last != Some(status) {
                last = Some(status);
                if proxy
                    .send_event(DesktopEvent::MailStatus(label(status)))
                    .is_err()
                {
                    break;
                }
            }
        }
    });
    Ok(runtime)
}

struct Inbox {
    root: Url,
    client: Client,
    client_id: String,
    displayed: HashSet<String>,
    pending: Option<Value>,
}

impl Inbox {
    fn new(root: Url) -> Result<Self> {
        let client = policy::client(&root)
            .map_err(|_| Unavailable)?
            .build()
            .map_err(|_| Unavailable)?;
        Ok(Self {
            root,
            client,
            client_id: Uuid::new_v4().to_string(),
            displayed: HashSet::new(),
            pending: None,
        })
    }

    async fn post(&self, path: &str, body: &Value, cookie: Option<&HeaderValue>) -> Result<Value> {
        let url = self.root.join(path).map_err(|_| Unavailable)?;
        if !policy::allows_navigation(&self.root, url.as_str()) {
            return Err(Unavailable);
        }
        let mut request = self.client.post(url).json(body);
        if let Some(value) = cookie {
            request = request.header(COOKIE, value);
        }
        let mut response = request.send().await.map_err(|_| Unavailable)?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Authorization),
            code if !code.is_success() => return Err(Unavailable),
            _ => {}
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Unavailable)? {
            if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
                return Err(Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| Unavailable)
    }

    async fn acknowledge(&mut self, cookie: Option<&HeaderValue>) -> Result<()> {
        if let Some(body) = &self.pending {
            let result = self.post(ACK, body, cookie).await?;
            // false means that the lease was superseded. Reclaim with a fresh token.
            result["acknowledged"].as_bool().ok_or(Unavailable)?;
            self.pending = None;
        }
        Ok(())
    }

    async fn poll(
        &mut self,
        cookie: Option<&HeaderValue>,
        show: impl AsyncFnOnce(String, String) -> Result<()>,
    ) -> Result<()> {
        self.acknowledge(cookie).await?;
        let batch = self
            .post(CLAIM, &json!({"clientId":self.client_id}), cookie)
            .await?;
        let Some(notice) = Notice::parse(&batch)? else {
            return Ok(());
        };
        if expired(notice.until)? {
            return Ok(());
        }
        if !self.displayed.contains(notice.id)
            && let Some((title, body)) = notice.preview
        {
            let shown = show(title, body).await;
            if expired(notice.until)? {
                return Ok(());
            }
            shown?;
            self.displayed.insert(notice.id.to_owned());
        }
        self.pending = Some(json!({"clientId":self.client_id,"id":notice.id,"token":notice.token}));
        self.acknowledge(cookie).await
    }
}

fn expired(until: f64) -> Result<bool> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Unavailable)?;
    Ok(until <= now.as_millis() as f64)
}

struct Notice<'a> {
    id: &'a str,
    token: &'a str,
    until: f64,
    preview: Option<(String, String)>,
}

fn number(value: &Value) -> Result<u64> {
    let n = value.as_f64().ok_or(Unavailable)?;
    if n.fract() != 0.0 || !(0.0..=9_007_199_254_740_991.0).contains(&n) {
        return Err(Unavailable);
    }
    Ok(n as u64)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

impl<'a> Notice<'a> {
    fn parse(batch: &'a Value) -> Result<Option<Self>> {
        number(&batch["latest"])?;
        let items = batch["items"].as_array().ok_or(Unavailable)?;
        for item in items {
            number(&item["sequence"])?;
            if !item["message"].is_object() {
                return Err(Unavailable);
            }
        }
        if let Some(cursor) = batch.get("cursor") {
            number(cursor)?;
        }
        let count = batch
            .get("total")
            .map(number)
            .transpose()?
            .unwrap_or(items.len() as u64);
        let urgent = match batch.get("urgent") {
            None => false,
            Some(value) => value.as_bool().ok_or(Unavailable)?,
        };
        let Some(lease) = batch.get("delivery") else {
            return if items.is_empty() {
                Ok(None)
            } else {
                Err(Unavailable)
            };
        };
        let id = nonempty(&lease["id"]).ok_or(Unavailable)?;
        let token = nonempty(&lease["token"]).ok_or(Unavailable)?;
        let until = lease["leaseUntil"].as_f64().ok_or(Unavailable)?;
        let latest = items
            .iter()
            .rev()
            .find(|item| item["message"]["importance"] == "high")
            .or_else(|| items.last());
        let preview = latest.map(|item| {
            let title = match (count > 1, urgent) {
                (true, true) => format!("Outlook · {count} 封新邮件（含重要邮件）"),
                (true, false) => format!("Outlook · {count} 封新邮件"),
                (false, true) => "Outlook 重要邮件".into(),
                (false, false) => "Outlook 新邮件".into(),
            };
            let message = &item["message"];
            let sender = nonempty(&message["sender"])
                .or_else(|| nonempty(&message["address"]))
                .unwrap_or("未知发件人");
            let subject = nonempty(&message["subject"]).unwrap_or("（无主题）");
            (title, format!("{sender}：{subject}"))
        });
        Ok(Some(Self {
            id,
            token,
            until,
            preview,
        }))
    }
}
