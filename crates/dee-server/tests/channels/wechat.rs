use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use tokio::{sync::mpsc, time::sleep};

#[tokio::test]
async fn webhook_auth_deduplication_and_one_automatic_reply_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let password = Uuid::new_v4().to_string();
    let webhook = Uuid::new_v4().to_string();
    let send_token = Uuid::new_v4().to_string();
    let authorization = format!("Bearer {send_token}");
    let (sender, mut sent) = mpsc::unbounded_channel();
    let bot = Router::new().route(
        "/v1/send",
        post(
            move |headers: HeaderMap, Json(payload): Json<Value>| async move {
                if !headers
                    .get("authorization")
                    .is_some_and(|value| value == authorization.as_str())
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                sender.send(payload).unwrap();
                Ok(Json(json!({"ok":true})))
            },
        ),
    );
    let send_url = format!("{}/v1/send", listen(bot).await);
    let key = Uuid::new_v4().to_string();
    let (endpoint, calls) = model::responses(vec!["演示任务完成。".to_owned()]).await;
    let model_url = format!("{endpoint}/v1");
    let mut vars = vec![
        ("PI_OFFLINE", "0"),
        ("WECHAT_ENABLED", "1"),
        ("WECHAT_SEND_URL", send_url.as_str()),
        ("WECHAT_WEBHOOK_KEY", webhook.as_str()),
        ("WECHAT_SEND_TOKEN", send_token.as_str()),
    ];
    // Keep the message queued until restart. Killing a running generation holds its lease for 240s.
    let app = Server::start(dir.path(), &password, &vars).await;
    let incoming = app.url("/channels/wechat/incoming");
    let submit =
        |token: &str, data: &Value| app.client.post(&incoming).bearer_auth(token).json(data);
    let mut input = json!({"binding":"primary","message_id":"9881","from_wxid":"wxid_test","text":"你好","media":[]});
    response(submit("wrong", &input), 401).await;
    let accepted = body(submit(&webhook, &input), 202).await;
    let id = accepted["conversationId"].as_i64().unwrap();
    let duplicate = body(submit(&webhook, &input), 202).await;
    assert_eq!(duplicate["conversationId"], id);
    input["message_id"] = json!("9882");
    input["text"] = json!("");
    assert_eq!(body(submit(&webhook, &input), 202).await["ignored"], true);
    let status = "/api/wechat/status";
    let before = body(app.get(status), 200).await;
    assert_eq!(before["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(before["queued"], 1);
    app.stop().await;

    vars.extend([
        ("LLM_BASE_URL", model_url.as_str()),
        ("LLM_MODEL", "gpt-5.4"),
        ("LLM_API_KEY", key.as_str()),
    ]);
    let app = Server::start(dir.path(), &password, &vars).await;
    let after = body(app.get(status), 200).await;
    assert_eq!(after["bindings"][0]["conversationId"], id);
    timeout(Duration::from_secs(16), async {
        let reply = sent.recv().await.expect("local send API closed");
        assert_eq!(reply["binding"], "primary");
        assert_eq!(reply["to"], "wxid_test");
        assert_eq!(reply["text"], "演示任务完成。");
        loop {
            let state = body(app.get(status), 200).await;
            assert_eq!(state["blocked"], 0);
            if state["queued"] == 0 && state["pending"] == 0 {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("automatic reply was not delivered");
    app.stop().await;
    assert!(matches!(
        sent.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let request = calls[0].check("/v1/responses", &key, "gpt-5.4");
    let last = request["input"].as_array().unwrap().last().unwrap();
    let history: Vec<Value> =
        serde_json::from_str(last["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(history.last().unwrap()["content"][0], "你好");
}
