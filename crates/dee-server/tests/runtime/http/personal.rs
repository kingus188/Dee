use super::*;
use std::{fs, sync::mpsc};

#[tokio::test]
async fn personal_memory_skills_and_vault_search_respect_history_and_path_limits() {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    let notes = vault.join("My-VPS/我的VPS/AI学习");
    fs::create_dir_all(notes.join("归档")).unwrap();
    fs::write(notes.join("现行.md"), "现行写作规则是先核对来源。\n").unwrap();
    fs::write(notes.join("归档/旧.md"), "归档里的旧写作规则。\n").unwrap();
    let mut cmd = command(&dir.path().join("data"), None);
    cmd.env("OBSIDIAN_ROOT", vault);
    let app = Http::configured(cmd).await;
    let memory = "/api/personal/memory";
    let skills = "/api/personal/skills";
    let created = app
        .post(memory, json!({"text":"回复用简体中文","requestId":"mem-1"}))
        .await;
    assert_eq!(created["item"]["status"], "approved");
    let id = &created["item"]["id"];
    let retry = app
        .post(memory, json!({"text":"另一条","requestId":"mem-1"}))
        .await;
    assert_eq!(retry["item"]["id"], *id);
    app.post(
        &format!("{memory}/{}/reject", id.as_str().unwrap()),
        json!({}),
    )
    .await;
    let skill = app.post(skills, json!({
        "name":"发布前检查","description":"准备部署时","body":"先跑 pnpm test。","requestId":"skill-1"
    })).await;
    assert_eq!(skill["item"]["status"], "approved");
    app.reject(
        skills,
        json!({
            "name":"发布前检查","description":"另一条","body":"别的步骤","requestId":"skill-2"
        }),
        400,
    )
    .await;
    app.reject(memory, json!({"text":"坏键","requestId":"__proto__"}), 400)
        .await;
    let listed = app.get("/api/personal").await;
    assert_eq!(by_id(&listed["memory"], id)["status"], "rejected");
    assert_eq!(listed["skills"][0]["name"], "发布前检查");
    assert_eq!(listed["knowledge"]["enabled"], true);
    let current = app.get("/api/knowledge/search?q=现行写作规则").await;
    assert_eq!(current["hits"][0]["path"], "My-VPS/我的VPS/AI学习/现行.md");
    let hidden = app.get("/api/knowledge/search?q=旧写作规则").await;
    assert_eq!(hidden["hits"], json!([]));
    let past = app
        .get("/api/knowledge/search?q=旧写作规则&history=1")
        .await;
    assert_eq!(past["hits"][0]["status"], "archived");
    let denied = app
        .client
        .get(app.url("/api/knowledge/read"))
        .query(&[("path", "../vault/外面.md")])
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 400);
}

const DATE: &str = "2026-10-26";
const ORIGINAL: &str = "## 今日进展\n\n1. 添加 Gina 的 OKR 录入。\n2. 配合刘博文测试 PartterX License 的生成。\n3. 排查 Bai Ying 邮箱收信问题。\n4. 处理日常系统事务。";
const FIRST: &str = "今天的日报：添加 Gina 的 OKR 录入；配合刘博文测试 PartterX License；排查 Bai Ying 邮箱收信；日常事务。";
const FOLLOW_UP: &str = "补充日报保存验证。";

fn report_result(request: &Value, tool: &str) -> Value {
    let history = transcript(request);
    let last = history.last().unwrap();
    assert_eq!(last["role"], "toolResult");
    assert_eq!(last["name"], tool);
    assert_eq!(last["isError"], false);
    serde_json::from_str(last["content"][0].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn daily_report_tools_read_before_each_save_and_match_the_api_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let updated = format!("{ORIGINAL}\n5. {FOLLOW_UP}");
    let confirmation = format!("已保存日报 {DATE}");
    let replies = [
        call("get_daily_report", json!({"date":DATE})),
        call(
            "save_daily_report",
            json!({"date":DATE,"markdown":ORIGINAL,"revision":null}),
        ),
        answer(&confirmation),
        call("get_daily_report", json!({"date":DATE})),
        call(
            "save_daily_report",
            json!({"date":DATE,"markdown":updated,"revision":1}),
        ),
        answer(&confirmation),
    ];
    // Check the requests in the test task so a failed assertion cannot be hidden by a retry.
    let (send, requests) = mpsc::channel();
    let replies = std::sync::Arc::new(std::sync::Mutex::new(replies.into_iter()));
    let model = provider(Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            send.send(body).unwrap();
            let reply = replies
                .lock()
                .unwrap()
                .next()
                .expect("unexpected report tool round");
            async move { response_events(reply.to_string()) }
        }),
    ))
    .await;
    let mut cmd = command(dir.path(), Some(&model));
    cmd.env("LLM_MODEL", "local-report-test");
    let mut app = Http::configured(cmd).await;
    let prefix = app.open("/direct").await;
    let report_path = format!("/api/daily-reports/{DATE}");
    let mut saved = Value::Null;
    for (round, (message, markdown)) in [(FIRST, ORIGINAL), (FOLLOW_UP, updated.as_str())]
        .into_iter()
        .enumerate()
    {
        app.post(&format!("{prefix}/messages"), json!({"text":message}))
            .await;
        app.wait_view(&prefix, |v| {
            v["busy"] == false
                && entries(v)
                    .iter()
                    .filter(|e| e["kind"] == "assistant" && e["text"] == confirmation)
                    .count()
                    == round + 1
        })
        .await;
        let calls: Vec<_> = requests.try_iter().collect();
        assert_eq!(calls.len(), 3);
        let tools = calls[0]["text"]["format"]["schema"]["properties"]["tool"]["enum"]
            .as_array()
            .unwrap();
        for name in ["get_daily_report", "save_daily_report"] {
            assert!(tools.iter().any(|tool| tool == name), "missing {name}");
        }
        assert_eq!(report_result(&calls[1], "get_daily_report"), saved);
        saved = report_result(&calls[2], "save_daily_report");
        assert_eq!(saved["revision"], round + 1);
        assert_eq!(saved["markdown"], markdown);
        assert_eq!(app.get(&report_path).await, saved);
        assert_eq!(app.get("/api/daily-reports").await[0]["date"], DATE);
    }
    app.restart().await;
    assert_eq!(app.get(&report_path).await, saved);
}
