use crate::{
    Binding, Config, Result,
    ilink::{self, Failure, Session},
    state::{self, Delivery, Store},
    valid_id,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode as Code, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use uuid::Uuid;

pub struct Bot {
    pub name: String,
    pub store: Store,
    pub session: Session,
    pub http: Client,
    pub webhook: String,
    pub key: String,
    pub allow: Vec<String>,
    expired: AtomicBool,
    sending: Mutex<()>,
}

impl Bot {
    pub fn expire(&self) -> Result<()> {
        self.expired.store(true, Ordering::Release);
        self.store.expire()
    }
    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::Acquire)
    }
}

pub struct App {
    pub bots: HashMap<String, Arc<Bot>>,
    token: String,
    cfg: Config,
}

fn allow(b: &Binding, session: Option<&Session>) -> Vec<String> {
    if b.allow_wxids.is_empty() {
        session
            .map(|s| vec![s.ilink_user_id.clone()])
            .unwrap_or_default()
    } else {
        b.allow_wxids.clone()
    }
}

impl App {
    pub fn open(cfg: Config, http: Client, token: String, key: String) -> Result<Self> {
        let mut bots = HashMap::new();
        for b in &cfg.bindings {
            let path = cfg.state_dir.join(&b.name);
            if !path
                .join("session.json")
                .try_exists()
                .map_err(|_| "cannot check session")?
            {
                eprintln!("{}: login required", b.name);
                continue;
            }
            let store = Store::open(path)?;
            let session = state::session(&store.path)?.ok_or("missing session")?;
            let expired = state::read(&store.path, "expired")?.is_some();
            bots.insert(
                b.name.clone(),
                Arc::new(Bot {
                    name: b.name.clone(),
                    store,
                    allow: allow(b, Some(&session)),
                    session,
                    http: http.clone(),
                    webhook: b.webhook.url.clone(),
                    key: key.clone(),
                    expired: AtomicBool::new(expired),
                    sending: Mutex::new(()),
                }),
            );
        }
        Ok(Self { cfg, bots, token })
    }
}

pub fn status(cfg: &Config) -> Result<Value> {
    let mut bindings = Vec::new();
    for b in &cfg.bindings {
        let dir = cfg.state_dir.join(&b.name);
        let session = state::session(&dir)?;
        let bot_id = session
            .as_ref()
            .map(|s| {
                s.ilink_bot_id
                    .chars()
                    .take(4)
                    .chain(['…'])
                    .collect::<String>()
            })
            .unwrap_or_default();
        let url = Url::parse(&b.webhook.url).map_err(|_| "invalid webhook")?;
        bindings.push(json!({"name":b.name,"logged_in":session.is_some(),"bot_id":bot_id,
            "expired":state::read(&dir,"expired")?.is_some(),"cursor_set":state::read(&dir,"cursor")?.is_some_and(|s|!s.is_empty()),
            "allowlist":allow(b,session.as_ref()),"webhook_host":&url[url::Position::BeforeHost..url::Position::AfterPort]}));
    }
    Ok(json!({"bindings":bindings}))
}

type Error = (Code, Json<Value>);
fn error(code: Code, reason: &str) -> Error {
    (code, Json(json!({"error":reason})))
}
fn storage<T>(_: T) -> Error {
    error(Code::INTERNAL_SERVER_ERROR, "binding state unavailable")
}

async fn auth(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let mut values = req.headers().get_all(header::AUTHORIZATION).iter();
    let valid = values
        .next()
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|s| bool::from(s.ct_eq(app.token.as_bytes())))
        && values.next().is_none();
    if !valid {
        return error(Code::UNAUTHORIZED, "unauthorized").into_response();
    }
    next.run(req).await
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/v1/send", post(send))
        .route(
            "/v1/status",
            get(|State(app): State<Arc<App>>| async move {
                status(&app.cfg).map(Json).map_err(storage)
            }),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), auth))
        .route("/healthz", get(|| async { "ok\n" }))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(app)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outgoing {
    binding: String,
    to: String,
    text: String,
}

async fn send(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> std::result::Result<Json<Value>, Error> {
    let req: Outgoing =
        serde_json::from_slice(&body).map_err(|_| error(Code::BAD_REQUEST, "invalid send body"))?;
    if req.binding.is_empty()
        || !valid_id(&req.to)
        || req.text.trim().is_empty()
        || req.text.chars().count() > 20_000
    {
        return Err(error(Code::BAD_REQUEST, "invalid send fields"));
    }
    let bot = app
        .bots
        .get(&req.binding)
        .ok_or_else(|| error(Code::NOT_FOUND, "unknown or unconfigured binding"))?;
    if !bot.allow.contains(&req.to) {
        return Err(error(Code::FORBIDDEN, "recipient outside allowlist"));
    }
    let mut ids = headers.get_all("x-pi-event-id").iter();
    let event = match ids.next() {
        Some(h) => Some(
            h.to_str()
                .ok()
                .filter(|s| !s.trim().is_empty() && s.len() <= 1024 && ids.next().is_none())
                .ok_or_else(|| error(Code::BAD_REQUEST, "invalid event id"))?,
        ),
        None => None,
    };
    let _guard = bot.sending.lock().await;
    let receipt = if let Some(event) = event {
        Some(
            Delivery::load(
                &bot.store.receipts().map_err(storage)?,
                &req.to,
                event,
                &req.text,
            )
            .map_err(storage)?
            .ok_or_else(|| error(Code::CONFLICT, "event id reused for different content"))?,
        )
    } else {
        None
    };
    let unknown = || {
        error(
            Code::CONFLICT,
            "delivery uncertain, check WeChat before retry",
        )
    };
    if receipt.as_ref().is_some_and(|r| r.pending) {
        return Err(unknown());
    }
    let mut chars = req.text.chars();
    for index in 0.. {
        let chunk: String = chars.by_ref().take(2000).collect();
        if chunk.is_empty() {
            break;
        }
        if receipt.as_ref().is_some_and(|r| index < r.parts) {
            continue;
        }
        if bot.expired() {
            return Err(error(Code::UNAUTHORIZED, "session expired"));
        }
        let token = bot
            .store
            .context(&req.to, None)
            .map_err(storage)?
            .ok_or_else(|| error(Code::CONFLICT, "no context_token"))?;
        let client_id = if let Some(r) = &receipt {
            // A crash or lost acknowledgement must not trigger a blind replay.
            r.record(&bot.store.receipts().map_err(storage)?, index, true)
                .map_err(storage)?;
            let key = state::fingerprint(&[&bot.name, &req.to, event.unwrap(), &index.to_string()]);
            format!(
                "wxbot-{:016x}",
                u64::from_be_bytes(key[..8].try_into().unwrap())
            )
        } else {
            format!("wxbot-{:016x}", Uuid::new_v4().as_u128() >> 64)
        };
        let result = ilink::request(bot.session.post(
            &bot.http,
            "sendmessage",
            json!({"msg":{
                "from_user_id":bot.session.ilink_bot_id,"to_user_id":req.to,"client_id":client_id,
                "message_type":2,"message_state":2,"context_token":token,
                "item_list":[{"type":1,"text_item":{"text":chunk}}]
            }}),
        ))
        .await;
        if result == Err(Failure::Expired) {
            bot.expire().map_err(storage)?;
        }
        if let Some(r) = &receipt {
            if result == Err(Failure::Unknown) {
                return Err(unknown());
            }
            r.record(
                &bot.store.receipts().map_err(storage)?,
                index + usize::from(result.is_ok()),
                false,
            )
            .map_err(storage)?;
        }
        match result {
            Ok(_) => (),
            Err(Failure::Expired) => return Err(error(Code::UNAUTHORIZED, "session expired")),
            Err(_) => return Err(error(Code::BAD_GATEWAY, "iLink send failed")),
        }
    }
    Ok(Json(json!({"ok":true})))
}
