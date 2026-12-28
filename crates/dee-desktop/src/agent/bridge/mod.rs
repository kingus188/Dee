use super::{Agent, Reply, dispatch, knowledge, peer, valid_uuid};
use crate::DesktopEvent;
use std::{
    env,
    fs::File,
    io::{self, Read},
    sync::{Arc, Mutex},
};
use tao::event_loop::EventLoopProxy;
use tokio::runtime::Handle;
use url::{Url, form_urlencoded::Serializer};
use wry::WebViewBuilder;

#[cfg(test)]
mod tests;

pub fn trusted(root: &Url, url: &str) -> bool {
    root.scheme() == "http"
        && root.host_str() == Some("127.0.0.1")
        && root.port_or_known_default().is_some_and(|port| port != 0)
        && root.path() == "/"
        && root.query().is_none()
        && url.split('#').next() == Some(root.as_str())
}

fn request<'a>(root: &Url, uri: &str, nonce: &str, body: &'a str) -> Option<(&'a str, &'a str)> {
    if !trusted(root, uri) || body.len() > 132_000 {
        return None;
    }
    let (token, rest) = body.split_once('\n')?;
    let (id, action) = rest.split_once('\n')?;
    (token == nonce && valid_uuid(id)).then_some((id, action))
}

fn reply(id: &str, result: Reply) -> DesktopEvent {
    let ok = result.is_ok();
    let body = result.unwrap_or_else(|error| {
        let mut encoded = Serializer::new(String::new());
        encoded.append_pair("error", error);
        encoded.finish()
    });
    let args = serde_json::json!([id, ok, body]);
    DesktopEvent::Script(format!("window.__deeReply?.(...{args})"))
}

pub fn attach<'a>(
    view: WebViewBuilder<'a>,
    root: &Url,
    runtime: Handle,
    proxy: EventLoopProxy<DesktopEvent>,
) -> io::Result<WebViewBuilder<'a>> {
    let home = dirs::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let dir = dirs::data_local_dir()
        .ok_or(io::ErrorKind::NotFound)?
        .join("Dee/native-agent");
    let agent = Arc::new(Mutex::new(Agent::open(&dir, home, &env::current_exe()?)?));
    let peer = peer::Peer::start(&dir, &runtime, agent.clone())?;
    let mut random = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let nonce = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let script = knowledge::bridge(include_str!("bridge.js"))?
        .replace("__NONCE__", &nonce)
        .replace("__ROOT__", root.as_str());
    let root = root.clone();
    let navigation = root.clone();
    Ok(view
        .with_navigation_handler(move |url| trusted(&navigation, &url))
        .with_initialization_script(script)
        .with_ipc_handler(move |msg| {
            if crate::connection::handle(&proxy, &root, &msg.uri().to_string(), msg.body()) {
                return;
            }
            // Wry reports the frame URL but not isMainFrame. Only the main script has the nonce.
            let Some((id, action)) = request(&root, &msg.uri().to_string(), &nonce, msg.body())
            else {
                return;
            };
            let (agent, proxy, id, action) = (
                agent.clone(),
                proxy.clone(),
                id.to_owned(),
                action.to_owned(),
            );
            let peer = peer.clone();
            runtime.spawn(async move {
                let result = match peer {
                    Some(p) if action.starts_with("peer") => p.action(&agent, &action).await,
                    None if action == "peerSnapshot\n" => Ok("{}".into()),
                    _ => dispatch(&agent, &action).await,
                };
                let _ = proxy.send_event(reply(&id, result));
            });
        }))
}
