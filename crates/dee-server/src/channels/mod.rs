mod graph;
pub(crate) mod mail;
pub(crate) mod teams;
pub(crate) mod wechat;

use crate::{api::reply::Reply, state::App};
use serde_json::Value;

pub(crate) async fn dispatch(app: &App, method: &str, url: &str, body: &Value) -> Option<Reply> {
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    if let Some(reply) = wechat::dispatch(app, method, path, body) {
        return Some(reply);
    }
    if let Some(reply) = mail::dispatch(app, method, url, body).await {
        return Some(reply);
    }
    teams::dispatch(app, method, url, body).await
}
