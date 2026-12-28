use super::*;
use std::sync::Arc;
use tokio::{sync::Notify, time::sleep};

#[tokio::test]
async fn schedule_retries_preserve_cancellation_and_background_stop_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Http::start(dir.path()).await;
    let prefix = app.open("").await;
    let schedules = format!("{prefix}/schedules");
    let management = format!("{prefix}/management");
    let body = json!({"text":"检查项目","minutesFromNow":10,"everyMinutes":30,"requestId":"test-schedule"});
    let created = app.post(&schedules, body.clone()).await;
    let id = created["item"]["id"].as_str().unwrap();
    assert_eq!(created["item"]["status"], "active");
    assert_eq!(app.post(&schedules, body.clone()).await["item"]["id"], id);
    for (action, status) in [
        ("pause", "paused"),
        ("resume", "active"),
        ("cancel", "cancelled"),
    ] {
        let result = app
            .post(&format!("{schedules}/{id}/{action}"), json!({}))
            .await;
        assert_eq!(result["item"]["status"], status);
    }
    let retry = app.post(&schedules, body).await;
    assert_eq!(retry["item"]["id"], id);
    assert_eq!(retry["item"]["status"], "cancelled");
    let panel = app.get(&management).await;
    assert_eq!(panel["schedules"].as_array().unwrap().len(), 1);
    assert_eq!(panel["schedules"][0]["status"], "cancelled");
    let job = app
        .post(
            &format!("{prefix}/background"),
            json!({
                "text":"执行一项可取消的任务","requestId":"test-stop-background"
            }),
        )
        .await;
    let job_id = &job["item"]["id"];
    let stop = format!("{prefix}/background/{}/stop", job_id.as_str().unwrap());
    app.post(&stop, json!({})).await;
    assert_eq!(
        by_id(&app.get(&management).await["background"], job_id)["status"],
        "cancelled"
    );
    let export = app
        .fetch(&format!("{prefix}/export.md"))
        .await
        .text()
        .await
        .unwrap();
    assert!(export.contains("Dee 会话"));
    app.restart().await;
    let panel = app.get(&management).await;
    assert_eq!(panel["schedules"][0]["id"], id);
    assert_eq!(panel["schedules"][0]["status"], "cancelled");
    assert_eq!(by_id(&panel["background"], job_id)["status"], "cancelled");
}

#[tokio::test]
async fn queued_background_and_one_shot_schedule_finish_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    // Occupy the worker until restart. Only queued work can be replayed safely.
    let started = Arc::new(Notify::new());
    let signal = started.clone();
    let release = Arc::new(Notify::new());
    let blocker_done = release.clone();
    let model = provider(Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let signal = signal.clone();
            let blocker_done = blocker_done.clone();
            async move {
                if transcript(&body)[0]["content"][0] == "占用后台队列" {
                    signal.notify_one();
                    blocker_done.notified().await;
                }
                response_events(answer(DONE).to_string())
            }
        }),
    ))
    .await;
    let mut app = Http::configured(command(dir.path(), Some(&model))).await;
    let prefix = app.open("").await;
    let background = format!("{prefix}/background");
    let blocker = app.post(&background, json!({"text":"占用后台队列"})).await;
    timeout(Duration::from_secs(15), started.notified())
        .await
        .unwrap();
    let scheduled = app
        .post(
            &format!("{prefix}/schedules"),
            json!({
                "text":"完成一次检查","minutesFromNow":0.25,"requestId":"schedule-recovery"
            }),
        )
        .await;
    let job = app
        .post(
            &background,
            json!({
                "text":"执行一个十秒的演示任务并报告","requestId":"background-recovery"
            }),
        )
        .await;
    let job_id = &job["item"]["id"];
    let runs = format!("{background}/{}/runs", job_id.as_str().unwrap());
    assert_eq!(app.get(&runs).await["items"][0]["status"], "queued");
    app.restart().await;
    release.notify_one();

    let management = format!("{prefix}/management");
    let schedule_id = &scheduled["item"]["id"];
    let schedule_runs = format!("{prefix}/schedules/{}/runs", schedule_id.as_str().unwrap());
    timeout(Duration::from_secs(30), async {
        loop {
            let panel = app.get(&management).await;
            let interrupted = by_id(&panel["background"], &blocker["item"]["id"]);
            assert_eq!(interrupted["status"], "failed");
            assert!(interrupted["result"].as_str().unwrap().contains("服务重启"));
            let job = by_id(&panel["background"], job_id);
            let schedule = by_id(&panel["schedules"], schedule_id);
            assert_ne!(job["status"], "failed", "{job}");
            if job["status"] == "done" && schedule["status"] == "completed" {
                assert!(job["conversationId"].as_i64().unwrap() > 0);
                assert_eq!(job["result"], DONE);
                assert_eq!(schedule["runs"], 1);
                let runs = app.get(&schedule_runs).await;
                assert_eq!(runs["items"].as_array().unwrap().len(), 1);
                let run = &runs["items"][0];
                assert_ne!(run["status"], "failed", "{run}");
                if run["status"] == "done" {
                    break;
                }
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("background job and schedule did not finish after restart");
}

#[tokio::test]
async fn schedule_rejects_malformed_bodies_and_reserved_keys_then_accepts_valid_request() {
    let dir = tempfile::tempdir().unwrap();
    let app = Http::start(dir.path()).await;
    let schedules = format!("{}/schedules", app.open("").await);
    for raw in ["null", "[]", "\"hello\"", "not-json"] {
        let response = app
            .client
            .post(app.url(&schedules))
            .header("content-type", "application/json")
            .body(raw)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{raw}");
    }
    for key in ["__proto__", "constructor", "prototype", &"x".repeat(101)] {
        app.reject(
            &schedules,
            json!({"text":"test","minutesFromNow":1,"requestId":key}),
            400,
        )
        .await;
    }
    let valid = app
        .post(
            &schedules,
            json!({"text":"valid","minutesFromNow":1,"requestId":"valid-1"}),
        )
        .await;
    assert_eq!(valid["item"]["status"], "active");
    let id = valid["item"]["id"].as_str().unwrap();
    app.post(&format!("{schedules}/{id}/cancel"), json!({}))
        .await;
}

#[tokio::test]
async fn production_auth_blocks_cross_origin_writes_crash_and_legacy_script() {
    let dir = tempfile::tempdir().unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    let mut cmd = command(dir.path(), None);
    cmd.env("NODE_ENV", "production")
        .env("DEMO_PASSWORD", &password)
        .env("ENABLE_CRASH_DEMO", "1");
    let app = Http::configured(cmd).await;
    let info = || app.client.get(app.url("/api/info"));
    assert_eq!(info().send().await.unwrap().status(), 401);
    assert_eq!(
        info()
            .header("authorization", "Basic invalid")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let auth = |request: RequestBuilder| request.basic_auth("demo", Some(&password));
    assert_eq!(auth(info()).send().await.unwrap().status(), 200);
    assert_eq!(
        auth(app.client.post(app.url("/api/crash")))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let create = auth(app.client.post(app.url("/api/conversations")))
        .header("origin", "https://another-example.com");
    assert_eq!(create.send().await.unwrap().status(), 403);
    assert_eq!(
        auth(app.client.get(app.url("/v3.js")))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn goal_without_checkpoint_reports_passively_and_checks_revisions_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Http::start(dir.path()).await;
    let prefix = app.open("").await;
    let goals = format!("{prefix}/goals");
    let mut body =
        json!({"text":"整理项目资料","criteria":"给出来源和结论","requestId":"http-goal-1"});
    let created = app.post(&goals, body.clone()).await;
    let item = &created["item"];
    let id = item["id"].as_str().unwrap();
    assert_eq!(app.post(&goals, body.clone()).await["item"]["id"], id);
    assert_eq!(
        app.get(&format!("{prefix}/management")).await["goals"][0]["id"],
        id
    );
    let report = app
        .wait_view(&prefix, |v| {
            entries(v).iter().any(|e| {
                e["kind"] == "assistant"
                    && e["text"]
                        .as_str()
                        .unwrap()
                        .contains("本轮没有提交有效检查点")
            })
        })
        .await;
    assert!(entries(&report).iter().any(|e| {
        e["kind"] == "assistant"
            && e["text"]
                .as_str()
                .unwrap()
                .contains("个人委托：整理项目资料")
    }));
    assert!(entries(&report).iter().all(|e| e["kind"] != "user"));
    assert_eq!(app.get("/api/goals").await["items"][0]["status"], "blocked");
    let cancel = format!("/api/goals/{id}/cancel");
    app.reject(&cancel, json!({"revision":0}), 409).await;
    app.post(
        &cancel,
        json!({"revision":item["revision"],"requestId":"http-cancel"}),
    )
    .await;
    app.restart().await;
    let global = app.get("/api/goals").await;
    assert_eq!(global["items"].as_array().unwrap().len(), 1);
    let goal = &global["items"][0];
    assert_eq!(goal["id"], id);
    assert_eq!(goal["status"], "cancelled");
    body["criteria"] = json!("");
    body["requestId"] = json!("invalid");
    app.reject(&goals, body, 400).await;
    app.reject(
        &format!("/api/goals/{id}/resume"),
        json!({"revision":goal["revision"],"input":"继续"}),
        409,
    )
    .await;
}

#[tokio::test]
async fn calendar_edit_preserves_pause_and_can_switch_to_minutes() {
    let dir = tempfile::tempdir().unwrap();
    let app = Http::start(dir.path()).await;
    let schedules = format!("{}/schedules", app.open("").await);
    let mut calendar =
        json!({"kind":"weekly","weekdays":[1,2,3,4,5],"time":"08:00","timeZone":"Asia/Shanghai"});
    let created = app
        .post(&schedules, json!({"text":"每日整理","calendar":calendar}))
        .await;
    let id = created["item"]["id"].as_str().unwrap();
    let edit = format!("{schedules}/{id}/edit");
    calendar["timeZone"] = json!("Asia/Tokyo");
    let modified = app
        .post(
            &edit,
            json!({
                "text":"调整后的整理","calendar":calendar,"revision":created["item"]["revision"]
            }),
        )
        .await;
    assert_eq!(modified["item"]["calendar"]["timeZone"], "Asia/Tokyo");
    assert_eq!(modified["item"]["status"], "active");
    let paused = app
        .post(&format!("{schedules}/{id}/pause"), json!({}))
        .await;
    calendar["timeZone"] = json!("Asia/Shanghai");
    calendar["time"] = json!("09:30");
    let adjusted = app
        .post(
            &edit,
            json!({
                "text":"暂停时修改","calendar":calendar,"revision":paused["item"]["revision"]
            }),
        )
        .await;
    assert_eq!(adjusted["item"]["status"], "paused");
    assert_eq!(adjusted["item"]["calendar"]["time"], "09:30");
    let minutes = app.post(&edit, json!({
        "text":"分钟计划","minutesFromNow":10,"everyMinutes":30,"revision":adjusted["item"]["revision"]
    })).await;
    assert!(minutes["item"].get("calendar").is_none());
    assert_eq!(minutes["item"]["everyMinutes"], 30);
}
