mod api;
mod ilink;
mod incoming;
mod qr;
mod state;
#[cfg(test)]
mod tests;

use reqwest::{Client, Url};
use serde::Deserialize;
use std::{
    collections::HashSet, env, fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::net::TcpListener;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Config {
    state_dir: PathBuf,
    local_api: LocalApi,
    bindings: Vec<Binding>,
}

#[derive(Deserialize)]
struct LocalApi {
    listen: SocketAddr,
    token: String,
}

#[derive(Deserialize)]
struct Binding {
    name: String,
    webhook: Webhook,
    #[serde(default)]
    allow_wxids: Vec<String>,
}

#[derive(Deserialize)]
struct Webhook {
    url: String,
    key: String,
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.encode_utf16().count() <= 256 && !id.chars().any(char::is_control)
}

impl Config {
    fn parse(data: &[u8]) -> Result<Self> {
        let cfg: Self = serde_json::from_slice(data).map_err(|_| "invalid config")?;
        let mut names = HashSet::new();
        if !cfg.local_api.listen.ip().is_loopback()
            || cfg.local_api.listen.port() == 0
            || cfg.local_api.token != "env:WECHAT_SEND_TOKEN"
            || cfg.bindings.is_empty()
            || !cfg.state_dir.is_absolute()
            || cfg.state_dir.parent().is_none()
        {
            return Err("invalid state_dir, bindings or local API");
        }
        for b in &cfg.bindings {
            let url = Url::parse(&b.webhook.url).map_err(|_| "invalid webhook")?;
            if !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
                || url.scheme() != "http"
                || b.webhook.url.contains('@')
                || url.query().is_some()
                || url.fragment().is_some()
                || b.webhook.key != "env:WECHAT_WEBHOOK_KEY"
            {
                return Err("webhook requires loopback HTTP and WECHAT_WEBHOOK_KEY");
            }
            if !(1..=32).contains(&b.name.len())
                || !b.name.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                })
                || !names.insert(&b.name)
                || !b.allow_wxids.iter().all(|id| valid_id(id))
            {
                return Err("invalid or duplicate binding");
            }
        }
        Ok(cfg)
    }
}

fn client() -> Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "HTTP client unavailable")
}

fn secret(name: &str) -> Result<String> {
    env::var(name)
        .ok()
        .filter(|s| (1..=8192).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or("missing or invalid WeChat token")
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (path, cmd) = match args.as_slice() {
        [flag, path, cmd @ ..] if flag == "--config" => (path.as_str(), cmd),
        cmd => ("/etc/wx-bot/config.json", cmd),
    };
    let cfg = Config::parse(&fs::read(path).map_err(|_| "cannot read config")?)?;
    if matches!(cmd, [s] if s=="status") {
        println!("{}", api::status(&cfg)?);
        return Ok(());
    }
    if env::var("PI_OFFLINE").as_deref() == Ok("1") {
        return Err("WeChat disabled in offline mode");
    }
    let http = client()?;
    match cmd {
        [action, name] if action == "login" => {
            if !cfg.bindings.iter().any(|b| &b.name == name) {
                return Err("unknown binding");
            }
            let store = state::Store::open(cfg.state_dir.join(name))?;
            let session = ilink::login(&http, ilink::AUTH, qr::display).await?;
            store.login(&session)?;
            println!("login ok ({name})");
            Ok(())
        }
        [action] if action == "run" => {
            let token = secret("WECHAT_SEND_TOKEN")?;
            let key = secret("WECHAT_WEBHOOK_KEY")?;
            if token == key {
                return Err("WeChat tokens must differ");
            }
            let listener = TcpListener::bind(cfg.local_api.listen)
                .await
                .map_err(|_| "cannot listen on local API address")?;
            let app = Arc::new(api::App::open(cfg, http, token, key)?);
            for bot in app.bots.values() {
                tokio::spawn(incoming::poll(bot.clone()));
            }
            axum::serve(listener, api::router(app))
                .await
                .map_err(|_| "local API failed")
        }
        _ => Err("usage: wx-bot [--config PATH] login BINDING | status | run"),
    }
}
