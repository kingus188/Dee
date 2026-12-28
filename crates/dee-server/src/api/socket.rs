use super::reply::error;
use super::routes::{chat_id, event, limit};
use crate::state::App;
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::Uri,
    response::Response,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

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
                }else if !peer && peer_route && !app.auth.basic_enabled(){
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
pub(super) async fn upgrade(State(app): State<Arc<App>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(14 * 1024 * 1024)
        .on_upgrade(move |socket| websocket(socket, app, false))
}
pub(super) async fn peer_upgrade(State(app): State<Arc<App>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(24 * 1024 * 1024)
        .on_upgrade(move |socket| websocket(socket, app, true))
}
