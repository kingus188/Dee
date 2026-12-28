use crate::{
    business::Business,
    chat::{self, App, Reply, error},
    config::{Catalog, env_value},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{
        Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::get,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    convert::Infallible,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio_stream::{StreamExt, wrappers::WatchStream};
use uuid::Uuid;

const COOKIE: &str = "__Host-pi-durable-session=";
pub struct Auth {
    basic: Option<String>,
    peer: Option<String>,
    key: [u8; 32],
}
impl Auth {
    fn new(pass: &str) -> Self {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self {
            peer: None,
            basic: (!pass.is_empty())
                .then(|| format!("Basic {}", STANDARD.encode(format!("demo:{pass}")))),
            key,
        }
    }
    pub fn peers_enabled(&self) -> bool {
        self.basic.is_some() || self.peer.is_some()
    }
    pub fn can_delegate(&self) -> bool {
        self.basic.is_some() || (self.peer.is_some() && env_value("AUTH_DISABLED") != "1")
    }
    fn credential(&self, raw: &[u8]) -> bool {
        [&self.peer, &self.basic]
            .into_iter()
            .flatten()
            .any(|s| bool::from(s.as_bytes().ct_eq(raw)))
    }
    fn sign(&self, expires: i64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("hmac key");
        mac.update(expires.to_string().as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }
    fn allowed(&self, headers: &HeaderMap) -> bool {
        let Some(expected) = &self.basic else {
            return true;
        };
        if let Some(h) = headers.get(header::AUTHORIZATION) {
            return bool::from(expected.as_bytes().ct_eq(h.as_bytes()));
        }
        let mut cookies = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(';'))
            .filter_map(|s| s.trim().strip_prefix(COOKIE));
        let Some((time, token)) = cookies.next().and_then(|s| s.split_once('.')) else {
            return false;
        };
        let Ok(expires) = time.parse::<i64>() else {
            return false;
        };
        cookies.next().is_none()
            && expires > Utc::now().timestamp()
            && bool::from(self.sign(expires).as_bytes().ct_eq(token.as_bytes()))
    }
}

fn same_origin(headers: &HeaderMap, local_only: bool) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
        || host.contains(['/', '@', '\\', '?', '#'])
        || (local_only
            && !host
                .parse::<axum::http::uri::Authority>()
                .is_ok_and(|authority| {
                    matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]")
                }))
        || headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && origin == url.origin().ascii_serialization()
        && url::Url::parse(&format!("{}://{host}", url.scheme()))
            .is_ok_and(|u| u.origin() == url.origin() && u.path() == "/")
}
async fn authorize(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let allowed = if path == "/api/peers/socket" {
        // Desktop authenticates in the first frame, before any RPC is dispatched.
        app.auth.peers_enabled()
    } else if path.starts_with("/api/peers/") {
        (app.auth.basic.is_some() && app.auth.allowed(req.headers()))
            || req
                .headers()
                .get(header::AUTHORIZATION)
                .is_some_and(|h| app.auth.credential(h.as_bytes()))
    } else {
        !req.headers()
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes().starts_with(b"Bearer "))
            && app.auth.allowed(req.headers())
    };
    if !allowed {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"Dee\", charset=\"UTF-8\"",
            )],
            "需要口令",
        )
            .into_response();
    }
    if !same_origin(
        req.headers(),
        app.auth.basic.is_none() && env_value("AUTH_DISABLED") != "1",
    ) {
        return response(error(403, "只接受同源请求"));
    }
    let issue = app.auth.basic.is_some()
        && req.method() == Method::GET
        && req.uri().path() == "/api/info"
        && req.headers().contains_key(header::AUTHORIZATION);
    let mut res = next.run(req).await;
    if issue {
        let expires = Utc::now().timestamp() + 3600;
        let cookie = format!(
            "{COOKIE}{expires}.{}; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Strict",
            app.auth.sign(expires)
        );
        res.headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().expect("session cookie"));
    }
    res
}
fn response((status, data): Reply) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CACHE_CONTROL, "no-store")],
        Json(data),
    )
        .into_response()
}
fn chat_id(path: &str, end: &str) -> Option<i64> {
    path.strip_prefix("/api/conversations/")?
        .strip_suffix(end)?
        .parse()
        .ok()
}
fn limit(path: &str) -> usize {
    if path == "/api/peers/conversations" {
        24 * 1024 * 1024
    } else if path.starts_with("/api/peers/tasks/") && path.ends_with("/artifacts") {
        1_500_000
    } else if chat_id(path, "/messages").is_some() || path == "/api/daylight/tasks/save" {
        14_000_000
    } else if path == "/api/notes" || chat_id(path, "/notes").is_some() {
        2_000_000
    } else {
        100_000
    }
}
fn event(app: &App, id: i64) -> Result<Value, rusqlite::Error> {
    chat::view(&app.locked(), id)
}
fn export(name: &str, text: String) -> Response {
    (
        [
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}.md\""),
            ),
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".into()),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        text,
    )
        .into_response()
}
async fn http(State(app): State<Arc<App>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path();
    if !path.starts_with("/api/") {
        return dee_web::serve_static(&app.root, &parts.uri, &parts.method).await;
    }
    let data = match parts.method {
        Method::GET => {
            if let Some(key) = path.strip_prefix("/api/teams/media/") {
                return match crate::channels::triage::screenshot(&app, key) {
                    Ok((name, mime, bytes)) => {
                        let escaped: String =
                            url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                        (
                            [
                                (header::CONTENT_TYPE, mime),
                                (
                                    header::CONTENT_DISPOSITION,
                                    format!("inline; filename*=UTF-8''{escaped}"),
                                ),
                                (header::CACHE_CONTROL, "private, no-store".into()),
                                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                                (header::CONTENT_SECURITY_POLICY, "default-src 'none'".into()),
                            ],
                            bytes,
                        )
                            .into_response()
                    }
                    Err(e) => response(e),
                };
            }
            if path.starts_with("/api/peers/tasks/")
                && path.contains("/artifacts/")
                && url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
                    .any(|(k, v)| k == "download" && v == "1")
            {
                let result = app.request("GET", &parts.uri.to_string(), &json!({})).await;
                if result.0 != 200 {
                    return response(result);
                }
                let item = &result.1["item"];
                if let (Some(name), Some(encoded)) = (item["name"].as_str(), item["data"].as_str())
                    && let Ok(data) = STANDARD.decode(encoded)
                {
                    let escaped: String = url::form_urlencoded::byte_serialize(name.as_bytes())
                        .collect::<String>()
                        .replace('+', "%20");
                    return (
                        [
                            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                            (
                                header::CONTENT_DISPOSITION,
                                format!("attachment; filename*=UTF-8''{escaped}"),
                            ),
                            (header::CACHE_CONTROL, "private, no-store".into()),
                            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                            (header::CONTENT_SECURITY_POLICY, "default-src 'none'".into()),
                        ],
                        data,
                    )
                        .into_response();
                }
                return response(error(500, "结果文件格式无效"));
            }
            if let ["", "api", "conversations", id, "images", entry, index] =
                path.split('/').collect::<Vec<_>>().as_slice()
            {
                if let (Ok(cid), Ok(eid), Ok(i)) = (id.parse(), entry.parse(), index.parse())
                    && let Some(part) = chat::image(&app.locked(), cid, eid, i)
                    && let (Some(mime), Some(encoded)) =
                        (part["mimeType"].as_str(), part["data"].as_str())
                    && let Ok(bytes) = STANDARD.decode(encoded)
                {
                    return (
                        [
                            (header::CONTENT_TYPE, mime),
                            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                            (header::CACHE_CONTROL, "private,no-store"),
                        ],
                        bytes,
                    )
                        .into_response();
                }
                return response(error(404, "图片不存在"));
            }
            if let Some(id) = chat_id(path, "/events") {
                if event(&app, id).is_err() {
                    return response(error(404, "会话不存在"));
                }
                let updates = WatchStream::new(app.changed.subscribe())
                    .map(move |_| {
                        event(&app, id).ok().map(|v| {
                            Ok::<_, Infallible>(Event::default().event("view").data(v.to_string()))
                        })
                    })
                    .take_while(Option::is_some)
                    .map(Option::unwrap);
                return Sse::new(updates)
                    .keep_alive(KeepAlive::default())
                    .into_response();
            }
            if let Some(id) = chat_id(path, "/export.md") {
                let Ok(v) = event(&app, id) else {
                    return response(error(404, "会话不存在"));
                };
                let mut text = format!("# Dee 会话 {id}\n");
                for e in v["entries"].as_array().into_iter().flatten() {
                    if e["kind"] != "tool"
                        && let Some(s) = e["text"].as_str().filter(|s| !s.is_empty())
                    {
                        text.push_str(&format!(
                            "\n## {}\n\n{s}\n",
                            if e["kind"] == "user" {
                                "用户"
                            } else {
                                "助手"
                            }
                        ));
                    }
                }
                return export(&format!("conversation-{id}"), text);
            }
            if path == "/api/notes/export.md" {
                let (status, v) = app.request("GET", "/api/notes", &json!({})).await;
                if status != 200 {
                    return response((status, v));
                }
                return export(
                    "notes",
                    v["memos"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n\n---\n\n"),
                );
            }
            json!({})
        }
        Method::POST => {
            let Ok(raw) = to_bytes(body, limit(path)).await else {
                return response(error(413, "请求太大"));
            };
            if raw.is_empty() {
                json!({})
            } else {
                match serde_json::from_slice(&raw) {
                    Ok(value) => value,
                    Err(_) => return response(error(400, "请求不是合法 JSON")),
                }
            }
        }
        _ => return response(error(405, "请求方法无效")),
    };
    response(
        app.request(parts.method.as_str(), &parts.uri.to_string(), &data)
            .await,
    )
}
async fn send(socket: &mut WebSocket, data: Value) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(15),
            socket.send(Message::Text(data.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    )
}
async fn websocket(mut socket: WebSocket, app: Arc<App>, peer: bool) {
    if peer {
        let Ok(Some(Ok(Message::Text(frame)))) =
            tokio::time::timeout(Duration::from_secs(10), socket.recv()).await
        else {
            return;
        };
        if frame.len() > 8192 {
            return;
        }
        let Ok(auth) = serde_json::from_str::<Value>(&frame) else {
            return;
        };
        if auth["type"] != "peer-auth"
            || !auth["authorization"]
                .as_str()
                .is_some_and(|s| app.auth.credential(s.as_bytes()))
            || !send(&mut socket, json!({"type":"peer-authenticated"})).await
        {
            return;
        }
    }
    let mut peer_updates = app.peer_changed.subscribe();
    let mut device: Option<String> = None;
    let mut updates = app.changed.subscribe();
    let mut watching = None;
    loop {
        tokio::select! {
            _=peer_updates.changed(),if device.is_some()=>{
                if !send(&mut socket,json!({"type":"event","event":"peer-tasks","data":{"deviceId":device}})).await{break}
            }
            _=updates.changed(),if watching.is_some()=>{
                let Ok(v)=event(&app,watching.unwrap()) else{break};
                if !send(&mut socket,json!({"type":"event","event":"view","data":v})).await{break}
            }
            incoming=socket.recv()=>{
                let text=match incoming{Some(Ok(Message::Text(text)))=>text,Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,_=>break};
                let Ok(v)=serde_json::from_str::<Value>(&text) else{break};
                let (Some(id),Some(method),Some(url))=(v["id"].as_str(),v["method"].as_str(),v["path"].as_str()) else{break};
                if v["type"]!="request"||id.len()>100||id.is_empty()||url.parse::<Uri>().is_err(){break}
                let data=v.get("body").cloned().unwrap_or_else(||json!({}));
                let path=url.split('?').next().unwrap_or(url);
                let peer_route=path.starts_with("/api/peers/");
                let (status,mut payload)=if peer && !(peer_route || (method=="GET" && path=="/api/info")){
                    error(403,"设备连接只允许协作接口")
                }else if !peer && peer_route && app.auth.basic.is_none(){
                    error(401,"协作需要设备配对")
                }else if text.len()>limit(path){error(413,"请求太大")}else{app.request(method,url,&data).await};
                if peer && method=="GET" && status==200 && path=="/api/peers/tasks"{
                    device=crate::peers::param(url,"deviceId");
                }
                if method=="GET" && status==200 && let Some(n)=chat_id(path,"/events"){
                    watching=Some(n);
                    if !send(&mut socket,json!({"type":"event","event":"view","data":payload})).await{break}
                    payload=json!({"ok":true});
                }
                let mut out=json!({"type":"response","id":id,"status":status});
                if status>=400{out["error"]=payload["error"].clone()}else{out["data"]=payload}
                if !send(&mut socket,out).await{break}
            }
        }
    }
}
async fn upgrade(State(app): State<Arc<App>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(14 * 1024 * 1024)
        .on_upgrade(move |socket| websocket(socket, app, false))
}
async fn peer_upgrade(State(app): State<Arc<App>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(24 * 1024 * 1024)
        .on_upgrade(move |socket| websocket(socket, app, true))
}
pub async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let (import, business_import) = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => (false, false),
        [arg] if arg == "--import-legacy" => (true, false),
        [arg] if arg == "--import-business" => (false, true),
        _ => return Err("用法：dee-server [--import-legacy | --import-business]".into()),
    };
    let disabled = env_value("AUTH_DISABLED") == "1";
    let pass = if disabled {
        String::new()
    } else {
        env_value("DEMO_PASSWORD")
    };
    if !import
        && !business_import
        && env_value("NODE_ENV") == "production"
        && !disabled
        && pass.is_empty()
    {
        return Err("生产环境必须设置 DEMO_PASSWORD 或显式启用 AUTH_DISABLED".into());
    }
    let address = if pass.is_empty() && !disabled {
        "127.0.0.1"
    } else {
        "0.0.0.0"
    };
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3000".into())
        .parse::<u16>()?;
    let data = PathBuf::from(std::env::var_os("DATA_DIR").unwrap_or_else(|| "data".into()));
    if import && !data.join("agent.sqlite").is_file() {
        return Err("DATA_DIR 缺少 agent.sqlite".into());
    }
    if business_import
        && !data.join("agent.sqlite").is_file()
        && !data.join("daylight.sqlite").is_file()
    {
        return Err("DATA_DIR 缺少业务源库".into());
    }
    fs::create_dir_all(&data)?;
    let file = data.join("dee.sqlite");
    let mut options = fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(data.join("dee.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "已有服务使用这个数据目录")?;
    if business_import {
        let database = env_value("DATABASE_URL");
        if database.is_empty() {
            return Err("导入业务数据需要显式设置 DATABASE_URL".into());
        }
        let business = Business::open(&database).await?;
        let counts = business.import_legacy(&data).await?;
        println!("业务导入已提交 {counts}");
        return Ok(());
    }
    options.open(&file)?;
    let db = Connection::open(file)?;
    if import {
        chat::init_schema(&db)?;
        crate::legacy::import(&db, &data)?;
        let count: i64 = db.query_row("SELECT count(*) FROM conversations", [], |r| r.get(0))?;
        println!("已核对旧版导入记录，目标库共有 {count} 个会话");
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind((address, port)).await?;
    let boots = chat::init(&db)?;
    crate::wechat::init(&db)?;
    crate::notifications::init(&db)?;
    let models = Catalog::load(&db)?;
    let database = env_value("DATABASE_URL");
    let business = if database == "sqlite" {
        let path = data.join("business.sqlite");
        options.open(&path)?;
        Some(Business::sqlite(path)?)
    } else if database.is_empty() {
        None
    } else {
        Some(Business::open(&database).await?)
    };
    let root = std::env::var_os("DEE_WEB_DIST")
        .map_or_else(|| PathBuf::from("apps/web/dist"), PathBuf::from);
    let mut auth = Auth::new(&pass);
    let token = env_value("PEER_TOKEN");
    if !token.is_empty() {
        if token.len() != 43
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err("PEER_TOKEN 格式无效".into());
        }
        auth.peer = Some(format!("Bearer {token}"));
    }
    let self_chat =
        crate::channels::self_chat::configured(&data, &models).map_err(|e| e.to_string())?;
    let app = Arc::new(App {
        db: Mutex::new(db),
        business,
        models,
        boots,
        root,
        started: chat::now(),
        auth,
        peer_changed: watch::channel(0).0,
        changed: watch::channel(0).0,
    });
    let router = Router::new()
        .route("/api/socket", get(upgrade))
        .route("/api/peers/socket", get(peer_upgrade))
        .fallback(http)
        .layer(middleware::from_fn_with_state(app.clone(), authorize))
        .route(
            "/channels/wechat/incoming",
            axum::routing::post(
                |State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes| {
                    crate::wechat::incoming(app, headers, body)
                },
            )
            .layer(axum::extract::DefaultBodyLimit::max(100_000)),
        )
        .with_state(app.clone());
    if let Some(worker) = self_chat {
        let service = app.clone();
        tokio::spawn(async move {
            if let Some(model) = service.models.model() {
                worker.run(model).await;
            }
        });
    }
    tokio::spawn(crate::wechat::work(app.clone()));
    if app.auth.peers_enabled() {
        tokio::spawn(crate::peers::work(app.clone()));
    }
    tokio::spawn(crate::notifications::work(app.clone()));
    tokio::spawn(crate::history::work(app.clone()));
    tokio::spawn(crate::channels::mail::work(app.clone()));
    tokio::spawn(crate::channels::triage::work(app.clone()));
    tokio::spawn(app.clone().work(true));
    for _ in 0..2 {
        tokio::spawn(app.clone().work(false));
    }
    println!("Dee listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_rejects_rebound_hosts_and_duplicate_origins() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "other.example".parse().unwrap());
        headers.insert(header::ORIGIN, "https://other.example".parse().unwrap());
        assert!(!same_origin(&headers, true));
        assert!(same_origin(&headers, false));
        headers.insert(header::HOST, "127.0.0.1:5000".parse().unwrap());
        headers.insert(header::ORIGIN, "http://127.0.0.1:5000".parse().unwrap());
        assert!(same_origin(&headers, true));
        headers.append(header::ORIGIN, "https://other.example".parse().unwrap());
        assert!(!same_origin(&headers, true));
    }

    #[test]
    fn cookie_requires_live_signature_and_single_value() {
        let auth = Auth::new("test");
        let mut headers = HeaderMap::new();
        assert!(!auth.allowed(&headers));
        let expires = Utc::now().timestamp() + 60;
        let token = format!("{COOKIE}{expires}.{}", auth.sign(expires));
        headers.insert(header::COOKIE, token.parse().unwrap());
        assert!(auth.allowed(&headers));
        assert!(!Auth::new("test").allowed(&headers));
        headers.append(header::COOKIE, token.parse().unwrap());
        assert!(!auth.allowed(&headers));
    }
}
