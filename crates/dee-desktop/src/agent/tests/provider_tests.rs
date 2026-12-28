use super::*;
use serde_json::{Value, json};

#[test]
fn privilege_does_not_follow_a_workspace_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let workspace = store.active().workspace.clone();
    let full = json!({"executable":"codex","args":[],"sandbox":"danger-full-access","approvalPolicy":"never"});
    store
        .select_config("codex".into(), workspace.clone(), false, full.clone())
        .unwrap();
    store
        .select("codex".into(), "/other".into(), false)
        .unwrap();
    assert_eq!(store.active().config["sandbox"], "read-only");
    store.select("codex".into(), workspace, false).unwrap();
    assert_eq!(store.active().config, full);
}

#[test]
fn malformed_disk_records_and_expired_requests_are_rejected() {
    use crate::agent::approval::{Decision, Gate};
    let mut gate = Gate::new(
        &json!(7),
        "approve",
        &json!({"tool":"test"}),
        Decision::Choice(json!("yes"), json!("no")),
    )
    .unwrap();
    let id = gate.display["id"].clone();
    assert!(gate.answer(&json!({"id":id,"allow":"true"})).is_err());
    gate.expires = tokio::time::Instant::now();
    assert!(gate.answer(&json!({"id":id,"allow":true})).is_err());
    assert_eq!(gate.reply(false, &Value::Null)["result"], "no");
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store.begin("test", "text").unwrap();
    store.active_mut().records = json!({"test":[]});
    store.save().unwrap();
    drop(store);
    assert!(Store::open(dir.path()).is_err());
}

async fn select(a: &Shared, v: Value) {
    dispatch(a, &format!("selectAgent\n{v}")).await.unwrap();
}
async fn snapshot(a: &Shared) -> Value {
    serde_json::from_str(&dispatch(a, "snapshot\n").await.unwrap()).unwrap()
}
async fn approval(a: &Shared) -> Value {
    timeout(Duration::from_secs(4), async {
        loop {
            let s = snapshot(a).await;
            assert!(s["busy"] == true, "{s}");
            if let Some(g) = s["external"]["approvals"].get(0) {
                assert_eq!(s["external"]["status"], "waiting");
                return g.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
async fn answer(a: &Shared, g: &Value, allow: bool, answers: Value) -> Reply {
    let input = json!({"id":g["id"],"allow":allow,"answers":answers});
    dispatch(a, &format!("answerApproval\n{input}")).await
}
fn last(s: &Value) -> &Value {
    &s["messages"].as_array().unwrap().last().unwrap()["text"]
}

#[tokio::test]
#[ignore = "Native Pi 1.10+ with empty temporary HOME and synthetic loopback model"]
async fn native_pi_loopback() {
    use axum::{Json, Router, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let bin = std::process::Command::new("which")
        .arg("pi")
        .output()
        .unwrap();
    assert!(bin.status.success());
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    let notes = dir.path().join("notes");
    fs::create_dir(&notes).unwrap();
    fs::write(notes.join("draft.md"), "title\nsynthetic-evidence").unwrap();
    {
        let mut agent = a.lock().unwrap();
        agent.pi = Some(String::from_utf8(bin.stdout).unwrap().trim().into());
        agent
            .knowledge
            .select(Some(notes.canonicalize().unwrap().to_str().unwrap().into()))
            .unwrap();
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = dir.path().join(".pi/agent");
    fs::create_dir_all(&models).unwrap();
    for file in ["SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md"] {
        fs::write(models.join(file), "fixture-private-system-data").unwrap();
    }
    fs::write(models.join("models.json"),json!({"providers":{"fixture":{"baseUrl":url,"api":"openai-completions","apiKey":"offline-only","models":[{"id":"local"}]}}}).to_string()).unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let step = received.clone();
    let app=Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>|{
        let n=step.fetch_add(1,Ordering::SeqCst);
        async move{
            assert!(!body.to_string().contains("fixture-private-system-data"));
            assert_eq!(body["model"],"local");
            let mut names:Vec<_>=body["tools"].as_array().unwrap().iter().map(|t|t["function"]["name"].as_str().unwrap()).collect();
            names.sort();
            assert_eq!(names,["dee_bash","dee_edit","dee_read","dee_write","read_local_knowledge","search_local_knowledge"]);
            let prev=body["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
            let tool=match n{
                0=>Some(("dee_write",json!({"path":"denied.txt","content":"never"}))),
                1=>{assert!(prev.contains("未授权"));Some(("dee_write",json!({"path":"allowed.txt","content":"ok"})))},
                2=>Some(("search_local_knowledge",json!({"query":"synthetic-evidence"}))),
                3=>{
                    let text=body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
                    let data:Value=serde_json::from_str(text).unwrap();
                    let hit=&data["hits"][0];
                    assert_eq!(hit["line"],2);
                    Some(("read_local_knowledge",json!({"path":hit["path"],"revision":hit["revision"],"line":2})))
                },
                4=>{assert!(prev.contains("current_observed_snapshot") && prev.contains("synthetic-evidence"));None},
                5=>{
                    assert!(body["messages"].to_string().contains("fixture complete"));
                    Some(("dee_edit",json!({"path":"allowed.txt","edits":[{"oldText":"ok","newText":"changed"}]})))
                },
                6=>Some(("dee_read",json!({"path":"allowed.txt"}))),
                7=>{assert!(prev.contains("changed"));Some(("dee_bash",json!({"command":"touch refused"})))},
                8=>{assert!(prev.contains("未授权"));None},
                _=>panic!("unexpected loopback request")
            };
            let (delta,finish)=if let Some((name,args))=tool{
                (json!({"role":"assistant","tool_calls":[{"index":0,"id":format!("test_{n}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),"tool_calls")
            }else{(json!({"role":"assistant","content":"fixture complete"}),"stop")};
            let stream=[json!({"index":0,"delta":delta,"finish_reason":null}),json!({"index":0,"delta":{},"finish_reason":finish})].map(|choice|format!("data: {}\n\n",json!({"id":"test","model":"local","object":"chat.completion.chunk","choices":[choice]}))).concat()+"data: [DONE]\n\n";
            ([("content-type","text/event-stream")],stream)
        }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    select(
        &a,
        json!({"kind":"pi","piModel":{"provider":"fixture","modelId":"local"},"piAccess":"ask"}),
    )
    .await;
    dispatch(&a, "send\nnative-pi\nsynthetic").await.unwrap();
    for (name, allow) in [
        ("dee_write", false),
        ("dee_write", true),
        ("search_local_knowledge", true),
        ("read_local_knowledge", true),
    ] {
        let gate = approval(&a).await;
        assert!(gate["title"].as_str().unwrap().contains(name));
        assert!(!dir.path().join("workspace/denied.txt").exists());
        if name == "dee_write" {
            assert!(!dir.path().join("workspace/allowed.txt").exists());
        }
        answer(&a, &gate, allow, json!({})).await.unwrap();
    }
    settled(&a, "done").await;
    assert_eq!(received.load(Ordering::SeqCst), 5);
    assert_eq!(last(&snapshot(&a).await), "fixture complete");
    assert_eq!(
        fs::read_to_string(dir.path().join("workspace/allowed.txt")).unwrap(),
        "ok"
    );
    assert!(!dir.path().join("workspace/denied.txt").exists());
    let thread = snapshot(&a).await["external"]["sessionId"].clone();
    assert!(thread.is_string());
    dispatch(&a, "send\nresume-pi\ncontinue synthetic")
        .await
        .unwrap();
    for (name, allow) in [("dee_edit", true), ("dee_read", true), ("dee_bash", false)] {
        let gate = approval(&a).await;
        assert!(gate["title"].as_str().unwrap().contains(name));
        answer(&a, &gate, allow, json!({})).await.unwrap();
    }
    settled(&a, "done").await;
    assert_eq!(snapshot(&a).await["external"]["sessionId"], thread);
    assert_eq!(received.load(Ordering::SeqCst), 9);
    assert_eq!(
        fs::read_to_string(dir.path().join("workspace/allowed.txt")).unwrap(),
        "changed"
    );
    assert!(!dir.path().join("workspace/refused").exists());
}

#[tokio::test]
#[ignore = "Requires the pinned macOS Codex binary; only a temporary HOME and loopback Responses provider"]
async fn native_app_server_loopback() {
    use axum::{Json, Router, routing::post};
    let bin = cli::sdk_binary(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move{
        let input=body["input"].to_string();
        assert!(input.contains("synthetic-first"));
        let second=input.contains("synthetic-second");
        if input.contains("synthetic-receipt"){
            let tools=body["tools"].as_array().unwrap();
            // Codex 0.179 declares this Plan-only question even in noninteractive exec.
            assert!(tools.iter().all(|t| t["type"]=="namespace" && t["name"]=="message_user"
                && t["tools"].as_array().is_some_and(|items|items.iter().all(|i|i["name"]=="request_user_input"))));
        }
        assert_eq!(body["model"],if second{"gpt-5.2"}else{"gpt-5.1"});
        let item=json!({"type":"message","id":"msg_a","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":if second{"resumed"}else{"started"}}]});
        let events=[
            json!({"type":"response.created","response":{"id":"resp_a"}}),
            json!({"type":"response.output_item.done","item":item}),
            json!({"type":"response.completed","response":{"id":"resp_a","status":"completed","usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}}),
        ].map(|v|format!("data: {v}\n\n")).concat();
        ([("content-type","text/event-stream")],events)
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let local = |s: &Session| {
        let mut cmd = cli::process(&s.workspace, &bin, dir.path());
        cmd.env("CODEX_HOME", dir.path())
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "127.0.0.1");
        for option in [
            "model_provider=\"test\"",
            "model_providers.test.name=\"test\"",
            "model_providers.test.wire_api=\"responses\"",
            "model_providers.test.request_max_retries=0",
            "model_providers.test.stream_max_retries=0",
            "features.multi_agent=false",
            "features.multi_agent_v2=false",
            "features.plugins=false",
            "features.hooks=false",
            "analytics.enabled=false",
            "check_for_update_on_startup=false",
        ] {
            cmd.args(["-c", option]);
        }
        cmd.arg("-c")
            .arg(format!("model_providers.test.base_url={}", json!(url)));
        cmd
    };
    let mut thread = String::new();
    for (id, model, expected) in [
        ("first", "gpt-5.1", "started"),
        ("second", "gpt-5.2", "resumed"),
    ] {
        let text = format!("synthetic-{id}");
        let wire = {
            let mut agent = a.lock().unwrap();
            agent.store.begin(id, &text).unwrap();
            let s = agent.store.active_mut();
            s.config["model"] = json!(model);
            providers::Wire::spawn(local(s), s, Some(a.clone())).unwrap()
        };
        let (_tx, rx) = oneshot::channel();
        let result = timeout(Duration::from_secs(15), wire.execute(&text, id, rx))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.1, expected);
        if thread.is_empty() {
            thread = result.0.clone();
        } else {
            assert_eq!(thread, result.0);
        }
        a.lock().unwrap().finish("done", Some(result)).unwrap();
    }
    let cmd = {
        let state = a.lock().unwrap();
        let s = state.store.active();
        let mut cmd = local(s);
        cmd.args(["-c", "model=\"gpt-5.2\""]);
        cmd.args(cli::command(s, &bin, dir.path()).as_std().get_args());
        cmd
    };
    let result = timeout(
        Duration::from_secs(15),
        cli::run(cmd, "codex", &thread, "synthetic-receipt"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, (thread, "resumed".into()));
}

#[tokio::test]
async fn catalogs_are_filtered_and_model_effort_reach_real_protocol_fields() {
    let dir = tempfile::tempdir().unwrap();
    for kind in ["codex", "claude", "omp", "pi"] {
        let a = fixture(dir.path());
        select(&a, json!({"kind":kind})).await;
        let data = dispatch(&a, "models\n").await.unwrap();
        assert!(!data.contains("private"));
        let rows: Value = serde_json::from_str(&data).unwrap();
        assert!(
            rows[0]["efforts"]
                .as_array()
                .unwrap()
                .contains(&json!("high"))
        );
        if kind == "pi" {
            assert_eq!(rows[0]["id"], r#"["local","b"]"#);
            select(
                &a,
                json!({"kind":"pi","piModel":{"provider":"local","modelId":"b"},"piEffort":"high"}),
            )
            .await;
        } else {
            assert_eq!(rows[0]["id"], "b");
            let mut c = snapshot(&a).await["agentConfig"].clone();
            c["model"] = json!("b");
            c["effort"] = json!("high");
            if kind == "omp" {
                c["access"] = json!("full");
            } else {
                let permissions = dispatch(&a, "permissions\n").await.unwrap();
                assert!(permissions.contains(if kind == "claude" {
                    "default"
                } else {
                    "on-request"
                }));
                assert!(!permissions.contains("manual"));
            }
            select(&a, json!({"kind":kind,"config":c})).await;
        }
        drop(a);
        let a = fixture(dir.path());
        turn(&a, &format!("{kind}\nconfigured"), "done").await;
        assert_eq!(snapshot(&a).await["model"]["model"], "b");
        if matches!(kind, "omp" | "pi") {
            turn(&a, &format!("{kind}2\nsecond"), "done").await;
        }
        assert!(
            !fs::read_to_string(dir.path().join("sessions-v1"))
                .unwrap()
                .contains("synthetic-private")
        );
    }
}

#[tokio::test]
async fn early_codex_approvals_are_scoped_and_independent() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    dispatch(&a, "send\nturn\ngrants").await.unwrap();
    let first = approval(&a).await;
    assert!(first["detail"].as_str().unwrap().contains("edit"));
    answer(&a, &first, false, json!({})).await.unwrap();
    let second = approval(&a).await;
    assert_ne!(first["id"], second["id"]);
    assert!(second["detail"].as_str().unwrap().contains("network"));
    answer(&a, &second, true, json!({})).await.unwrap();
    settled(&a, "done").await;
    assert_eq!(last(&snapshot(&a).await), "scoped");
}

#[tokio::test]
async fn approvals_are_bound_once_and_secrets_stay_out_of_storage() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    dispatch(&a, "send\napprove\nask").await.unwrap();
    let g = approval(&a).await;
    assert_eq!(last(&snapshot(&a).await), "partial");
    assert!(
        answer(&a, &json!({"id":"stale"}), true, json!({}))
            .await
            .is_err()
    );
    answer(&a, &g, true, json!({})).await.unwrap();
    assert!(answer(&a, &g, true, json!({})).await.is_err());
    let q = approval(&a).await;
    assert_eq!(q["questions"][0]["secret"], true);
    assert!(answer(&a, &q, true, json!({})).await.is_err());
    answer(&a, &q, true, json!({"x":"answer"})).await.unwrap();
    settled(&a, "done").await;
    let s = snapshot(&a).await;
    assert_eq!(last(&s), "ok");
    assert!(
        !fs::read_to_string(dir.path().join("sessions-v1"))
            .unwrap()
            .contains("answer")
    );
    let r = &s["runs"][0];
    let review = format!(
        "reviewRun\n{}",
        json!({"sessionId":r["sessionId"],"requestId":"approve","decision":"accepted","expectedRevision":0,"resultVersion":r["resultVersion"]})
    );
    dispatch(&a, &review).await.unwrap();
    assert!(dispatch(&a, &review).await.is_err());
    drop(a);
    let a = fixture(dir.path());
    assert_eq!(snapshot(&a).await["runs"][0]["review"], "accepted");
    dispatch(&a, "send\nmcp\nmcp").await.unwrap();
    let g = approval(&a).await;
    assert!(g["detail"].as_str().unwrap().contains("peer_sessions"));
    answer(&a, &g, false, json!({})).await.unwrap();
    settled(&a, "done").await;
    assert_eq!(last(&snapshot(&a).await), "decline");
}

#[tokio::test]
async fn eof_and_abort_revoke_pending_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    for prompt in ["eof", "ask"] {
        dispatch(&a, &format!("send\n{prompt}\n{prompt}"))
            .await
            .unwrap();
        let g = approval(&a).await;
        if prompt == "ask" {
            dispatch(&a, "abort\n").await.unwrap();
        }
        settled(
            &a,
            if prompt == "ask" {
                "cancelled"
            } else {
                "failed"
            },
        )
        .await;
        assert!(answer(&a, &g, true, json!({})).await.is_err());
        assert_eq!(snapshot(&a).await["external"]["approvals"], json!([]));
    }
}

#[tokio::test]
async fn acp_load_skips_history_and_never_grants_persistent_access() {
    let dir = tempfile::tempdir().unwrap();
    for (req, expected) in [("first", "yes"), ("second", "no")] {
        let a = fixture(dir.path());
        select(&a, json!({"kind":"acp"})).await;
        dispatch(&a, &format!("send\n{req}\n{req}")).await.unwrap();
        let g = approval(&a).await;
        answer(&a, &g, req == "first", json!({})).await.unwrap();
        settled(&a, "done").await;
        let s = snapshot(&a).await;
        assert_eq!(last(&s), expected);
        assert_eq!(s["external"]["sessionId"], "acp-native");
    }
}

#[tokio::test]
async fn claude_control_answers_cancellation_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    select(&a, json!({"kind":"claude"})).await;
    for (prompt, expected) in [
        ("question", "red"),
        ("second", "deny"),
        ("cancel", "cancelled"),
    ] {
        dispatch(&a, &format!("send\n{prompt}\n{prompt}"))
            .await
            .unwrap();
        let g = approval(&a).await;
        match prompt {
            "question" => {
                assert!(
                    answer(&a, &g, true, json!({"Color?":"blue"}))
                        .await
                        .is_err()
                );
                answer(&a, &g, true, json!({"Color?":"red"})).await.unwrap();
            }
            "second" => {
                answer(&a, &g, false, json!({})).await.unwrap();
            }
            _ => {}
        }
        settled(&a, "done").await;
        assert_eq!(last(&snapshot(&a).await), expected);
        assert!(answer(&a, &g, true, json!({})).await.is_err());
    }
}

#[tokio::test]
async fn receipts_only_use_restricted_resume_and_renderer_cannot_reserve_them() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    for (kind, result) in [("codex", "答复\n第2行"), ("claude", "claude")] {
        select(&a, json!({"kind":kind})).await;
        let body = format!("peer-result-{kind}\nreceipt");
        assert!(a.lock().unwrap().send(a.clone(), &body).is_err());
        turn(&a, &format!("{kind}\nstart"), "done").await;
        assert!(dispatch(&a, &format!("send\n{body}")).await.is_err());
        a.lock().unwrap().send(a.clone(), &body).unwrap();
        settled(&a, "done").await;
        assert_eq!(last(&snapshot(&a).await), result);
    }
}

#[tokio::test]
async fn renderer_cannot_set_cli_environment_or_open_hidden_and_indirect_paths() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixture(dir.path());
    for c in [
        json!({"executable":"/bin/sh","args":[]}),
        json!({"executable":"acp","args":["--token","private"]}),
        json!({"executable":"acp","env":{},"args":[]}),
        json!({"executable":"acp","args":[],"access":"yes"}),
    ] {
        assert!(
            dispatch(
                &a,
                &format!("selectAgent\n{}", json!({"kind":"acp","config":c}))
            )
            .await
            .is_err()
        );
    }
    let root = dir.path().join("workspace");
    fs::write(root.join("doc.md"), "test").unwrap();
    std::os::unix::fs::symlink(root.join("doc.md"), root.join("link.md")).unwrap();
    let a = a.lock().unwrap();
    for path in [
        "link.md",
        ".hidden",
        "../fake",
        "https://example.org",
        "/tmp",
    ] {
        assert!(files::document(&a, &json!({"path":path}).to_string()).is_err());
    }
    assert!(files::document(&a, r#"{"path":"doc.md"}"#).is_ok());
}
