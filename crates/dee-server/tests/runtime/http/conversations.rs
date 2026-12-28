use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::task::JoinSet;

#[tokio::test]
async fn chat_attachments_sse_todos_export_fork_and_abort() {
    let dir = tempfile::tempdir().unwrap();
    let app = Http::start(dir.path()).await;
    let prefix = app.open("").await;
    let messages = format!("{prefix}/messages");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a7l8AAAAASUVORK5CYII=";
    let body = json!({"text":"聊天回归","requestId":"chat-regression","attachments":[
        {"name":"note.md","mimeType":"text/markdown","data":STANDARD.encode("测试笔记")},
        {"name":"pixel.png","mimeType":"image/png","data":png}
    ]});
    let accepted = app.post(&messages, body.clone()).await;
    assert!(accepted["submissionId"].is_number());
    assert_eq!(
        app.post(&messages, body).await["submissionId"],
        accepted["submissionId"]
    );
    let view = app
        .wait_view(&prefix, |v| {
            v["busy"] == false
                && entries(v)
                    .iter()
                    .any(|e| e["kind"] == "assistant" && e["text"] == DONE)
        })
        .await;
    let mut users = entries(&view).iter().filter(|e| e["kind"] == "user");
    let user = users.next().unwrap();
    assert!(users.next().is_none());
    assert_eq!(user["text"], "聊天回归");
    let files = user["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(view["notes"]["todos"], json!([]));

    let daylight = app.get("/api/daylight").await;
    let tasks = daylight["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), TODOS.len());
    for title in TODOS {
        assert!(
            tasks
                .iter()
                .any(|t| t["title"] == title && t["status"] == "done"),
            "{tasks:?}"
        );
        assert!(
            entries(&view).iter().any(|e| {
                e["kind"] == "tool"
                    && e["name"] == "todo"
                    && e["isError"] == false
                    && e["text"].as_str().unwrap().contains(title)
            }),
            "missing todo result for {title}"
        );
    }
    let image = files.iter().find(|a| a["kind"] == "image").unwrap();
    let response = app.fetch(image["url"].as_str().unwrap()).await;
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(
        response.bytes().await.unwrap(),
        STANDARD.decode(png).unwrap()
    );
    let export = app
        .fetch(&format!("{prefix}/export.md"))
        .await
        .text()
        .await
        .unwrap();
    assert!(export.contains("聊天回归") && export.contains(DONE));

    let last = entries(&view)
        .iter()
        .rfind(|e| e["kind"] == "assistant")
        .unwrap();
    let fork = app
        .post(&format!("{prefix}/fork"), json!({"entryId":last["id"]}))
        .await;
    let branch = conversation(&fork);
    assert_ne!(branch, prefix);
    assert_eq!(app.view(&branch).await["notes"], view["notes"]);
    app.post(
        &format!("{branch}/messages"),
        json!({"text":"停止检查","requestId":"stop-check"}),
    )
    .await;
    app.wait_view(&branch, |v| {
        v["live"]["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|t| t["name"] == "wait_seconds" && t["status"] == "running")
        })
    })
    .await;
    app.post(&format!("{branch}/abort"), json!({})).await;
    app.wait_view(&branch, |v| v["busy"] == false).await;
    app.reject(
        &messages,
        json!({"text":"x","attachments":[
            {"name":"bad.png","mimeType":"image/png","data":"@@@@"}
        ]}),
        400,
    )
    .await;
}

fn contains(view: &Value, text: &str) -> bool {
    entries(view).iter().any(|e| e["text"] == text)
}

async fn steer(app: &Http, prefix: &str, text: &str) -> Value {
    app.post(
        &format!("{prefix}/messages"),
        json!({"text":text,"mode":"steer"}),
    )
    .await;
    app.wait_view(prefix, |v| contains(v, text)).await
}

#[tokio::test]
async fn concurrent_direct_chat_switches_topics_and_persists_both_histories() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Http::start(dir.path()).await;
    let mut requests = JoinSet::new();
    for _ in 0..8 {
        let request = app.request("/api/conversations/direct", json!({}));
        requests.spawn(async move {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 200);
            conversation(&response.json().await.unwrap())
        });
    }
    let opened = requests.join_all().await;
    let prefix = &opened[0];
    assert!(opened.iter().all(|path| path == prefix));
    assert_eq!(
        app.get("/api/conversations")
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let panel = format!("{prefix}/management");
    app.post(
        &format!("{prefix}/schedules"),
        json!({"text":"稍后整理资料","minutesFromNow":60}),
    )
    .await;
    let first = "先聊今天的安排";
    let second = "换个话题，晚餐吃什么";
    let third = "这是独立的新对话";
    steer(&app, prefix, first).await;
    app.wait_view(prefix, |v| {
        entries(v)
            .iter()
            .any(|e| e["kind"] == "assistant" && e["text"] == DONE)
    })
    .await;
    assert!(contains(&steer(&app, prefix, second).await, first));
    app.post(&format!("{prefix}/abort"), json!({})).await;
    assert_eq!(app.get(&panel).await["schedules"][0]["status"], "active");
    app.open("").await;
    assert_eq!(&app.open("/direct").await, prefix);
    let next = app.open("/direct/new").await;
    assert_ne!(&next, prefix);
    assert_eq!(app.open("/direct").await, next);
    assert!(entries(&app.view(&next).await).is_empty());
    assert!(!contains(&steer(&app, &next, third).await, first));
    assert_eq!(app.get(&panel).await["schedules"][0]["status"], "active");
    app.restart().await;
    assert_eq!(app.open("/direct").await, next);
    let old = app.view(prefix).await;
    assert!(contains(&old, first) && contains(&old, second));
    assert!(contains(&app.view(&next).await, third));
    assert_eq!(app.get(&panel).await["schedules"][0]["status"], "active");
}

#[tokio::test]
async fn direct_chat_requires_authentication_and_same_origin() {
    let dir = tempfile::tempdir().unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    let mut cmd = command(dir.path(), None);
    cmd.env("DEMO_PASSWORD", &password);
    let app = Http::configured(cmd).await;
    for path in ["/api/conversations/direct", "/api/conversations/direct/new"] {
        let request = || app.client.post(app.url(path));
        assert_eq!(request().send().await.unwrap().status(), 401);
        let authorized = || request().basic_auth("demo", Some(&password));
        assert_eq!(
            authorized()
                .header("origin", "https://untrusted.example")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            authorized()
                .header("origin", &app.root)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
}

#[tokio::test]
async fn archived_conversation_is_read_only_after_restart_and_removal_only_hides_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Http::start(dir.path()).await;
    let list = "/api/conversations";
    let first = app.post(list, json!({})).await;
    let second = app.post(list, json!({})).await;
    let prefix = conversation(&first);
    let other = conversation(&second);
    let status = format!("{prefix}/status");
    assert_eq!(
        by_id(&app.get(list).await, &first["id"])["status"],
        "active"
    );
    app.post(&status, json!({"status":"waiting"})).await;
    assert_eq!(app.view(&prefix).await["status"], "waiting");
    app.reject(&status, json!({"status":"running"}), 400).await;
    let schedule = app.post(&format!("{prefix}/schedules"), json!({
        "text":"归档前的计划","minutesFromNow":10,"everyMinutes":0,"requestId":"shelf-schedule"
    })).await;
    assert_eq!(schedule["item"]["status"], "active");

    let archive = format!("{prefix}/archive");
    let archived = app.post(&archive, json!({})).await;
    let at = archived["archivedAt"].as_str().unwrap();
    assert!(!at.is_empty());
    assert_eq!(app.post(&archive, json!({})).await["archivedAt"], at);
    let items = app.get(list).await;
    assert_eq!(by_id(&items, &first["id"])["archivedAt"], at);
    assert!(by_id(&items, &second["id"])["archivedAt"].is_null());
    let view = app.view(&prefix).await;
    assert_eq!(view["readOnly"], true);
    assert_eq!(view["status"], "waiting");
    assert_eq!(view["archivedAt"], at);
    app.reject(
        &format!("{prefix}/messages"),
        json!({"text":"should not send"}),
        409,
    )
    .await;
    app.restart().await;
    let view = app.view(&prefix).await;
    assert_eq!(view["status"], "waiting");
    assert_eq!(view["readOnly"], true);
    let panel = app.get(&format!("{prefix}/management")).await;
    assert_eq!(panel["schedules"].as_array().unwrap().len(), 1);
    assert_eq!(panel["schedules"][0]["status"], "cancelled");

    let restored = app.post(&format!("{prefix}/restore"), json!({})).await;
    assert_eq!(restored.get("archivedAt"), Some(&Value::Null));
    assert_eq!(restored["status"], "waiting");
    assert!(app.view(&prefix).await.get("readOnly").is_none());
    assert_eq!(
        by_id(&app.get(list).await, &first["id"]).get("archivedAt"),
        Some(&Value::Null)
    );
    let remove = format!("{other}/remove");
    app.post(&remove, json!({})).await;
    let items = app.get(list).await;
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != second["id"])
    );
    assert_eq!(by_id(&items, &first["id"])["id"], first["id"]);
    app.fetch(&format!("{other}/management")).await;
    let missing = app
        .client
        .post(app.url("/api/conversations/999999/archive"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 400);
    assert!(
        missing.json::<Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("不在列表")
    );
    assert_eq!(
        app.client
            .post(app.url(&remove))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}
