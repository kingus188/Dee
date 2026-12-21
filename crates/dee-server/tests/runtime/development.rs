use super::*;
use axum::{Json, Router, routing::post};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{fs, io::Write};

// This test builds repository objects only inside its own temporary directory.
fn git(root: &Path, args: &[&str], input: &str) -> String {
    assert!(root.parent().unwrap().join("synthetic.fixture").is_file());
    let mut cmd = std::process::Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    cmd.stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = cmd.wait_with_output().unwrap();
    assert!(result.status.success(), "{args:?}");
    String::from_utf8(result.stdout).unwrap().trim().into()
}
fn repo(root: &Path) -> String {
    fs::create_dir(root).unwrap();
    fs::write(root.parent().unwrap().join("synthetic.fixture"), "").unwrap();
    git(
        root,
        &["init", "--quiet", "--template=", "--initial-branch=main"],
        "",
    );
    let body = "fn add(a:i32,b:i32)->i32 { a-b }\n";
    let blob = git(root, &["hash-object", "-w", "--stdin"], body);
    let tree = git(root, &["mktree"], &format!("100644 blob {blob}\tmain.rs\n"));
    let raw = format!(
        "tree {tree}\nauthor Fixture <fixture@example.invalid> 1700000000 +0000\ncommitter Fixture <fixture@example.invalid> 1700000000 +0000\n\nstart\n"
    );
    let base = git(
        root,
        &["hash-object", "-w", "--stdin", "-t", "commit"],
        &raw,
    );
    fs::write(root.join(".git/refs/heads/main"), &base).unwrap();
    fs::write(root.join("main.rs"), body).unwrap();
    git(root, &["read-tree", &base], "");
    git(root, &["update-index", "--refresh"], "");
    base
}
fn mock(input: &Value) -> Value {
    let history = input["input"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    let spec = input["text"]["format"]["schema"]["properties"]["tool"]["enum"].to_string();
    let call =
        |name: &str, args: Value| json!({"tool":name,"text":"","arguments":args.to_string()});
    let done = |text: &str| json!({"tool":"","text":text,"arguments":""});
    if spec.contains("edit_source") {
        assert!(!spec.contains("delegate"));
        if history.contains("changed") {
            done("修正了加法")
        } else if history.contains("totalLines") {
            assert!(history.contains("a-b"));
            call(
                "edit_source",
                json!({"path":"main.rs","old":"a-b","new":"a+b"}),
            )
        } else {
            call("read_source", json!({"path":"main.rs"}))
        }
    } else if history.contains("toolResult") {
        done("已收到任务编号")
    } else {
        call(
            "investigate_issue",
            json!({"mode":"develop","repo":"demo","kind":"fix","agent":"codex","problem":"修正 add 加法"}),
        )
    }
}
async fn post_message(url: &str, text: String) {
    let response = reqwest::Client::new()
        .post(format!("{url}/1/messages"))
        .json(&json!({"text":text,"requestId":uuid::Uuid::new_v4().to_string()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
}

#[tokio::test]
#[ignore = "Uses a local Codex CLI, loopback Responses simulator and synthetic Git repository only"]
async fn develop_branch_then_explicit_local_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("demo");
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    let base = repo(&root);
    let checks = if cfg!(target_os = "macos") {
        "#grep -q a+b main.rs"
    } else {
        ""
    };
    let repos = format!("demo={}{checks}", root.display());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = format!("http://{}/v1", listener.local_addr().unwrap());
    let api=Router::new().route("/v1/responses",post(|Json(body):Json<Value>|async move{
        let item=json!({"type":"message","id":"msg_a","role":"assistant","phase":"final_answer",
            "content":[{"type":"output_text","text":mock(&body).to_string()}]});
        let stream=[json!({"type":"response.created","response":{"id":"resp_test"}}),
            json!({"type":"response.output_item.done","item":item}),
            json!({"type":"response.completed","response":{"id":"resp_test","status":"completed","usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}})
        ].map(|v|format!("data: {v}\n\n")).concat();
        ([("content-type","text/event-stream")],stream)
    }));
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let (mut child, addr) = configured(&data, Some(&provider), None, Some(&repos)).await;
    let url = format!("{addr}/api/conversations");
    let client = reqwest::Client::new();
    assert_eq!(client.post(&url).send().await.unwrap().status(), 201);
    let db = Connection::open_with_flags(data.join("dee.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    post_message(&url, "请修复 demo 仓库里的 add 函数并提交本地分支".into()).await;
    let task = timeout(Duration::from_secs(35), async {
        loop {
            let item: Option<String> = db
                .query_row(
                    "SELECT data FROM task_items WHERE kind='background'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            if let Some(raw) = item {
                let v: Value = serde_json::from_str(&raw).unwrap();
                assert_ne!(v["status"], "failed", "{}", v["result"]);
                if v["status"] == "done" {
                    break v;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await
        }
    })
    .await
    .unwrap();
    let change = &task["investigation"]["change"];
    assert_eq!(change["base"], base);
    assert_eq!(git(&root, &["rev-parse", "HEAD"], ""), base);
    assert!(
        fs::read_to_string(root.join("main.rs"))
            .unwrap()
            .contains("a-b")
    );
    let id = task["id"].as_str().unwrap();
    assert!(git(&root, &["show", &format!("fix/pi-{id}:main.rs")], "").contains("a+b"));
    child.kill().await.unwrap();
    let (_restarted, second) = configured(&data, Some(&provider), None, Some(&repos)).await;
    let url = format!("{second}/api/conversations");
    post_message(&url, format!("确认合并 {id}")).await;
    timeout(Duration::from_secs(12),async{
        loop{
            let status:Option<String>=db.query_row("SELECT json_extract(data,'$.investigation.merge.status') FROM task_items WHERE id=?",[id],|r|r.get(0)).unwrap();
            if status.as_deref()==Some("merged"){break}
            tokio::time::sleep(Duration::from_millis(100)).await
        }
    }).await.unwrap_or_else(|_|{
        let msg:String=db.query_row("SELECT text FROM entries ORDER BY id DESC LIMIT 1",[],|r|r.get(0)).unwrap();
        panic!("merge did not complete: {msg}")
    });
    let after = git(&root, &["rev-parse", "HEAD"], "");
    assert_ne!(after, base);
    assert_eq!(git(&root, &["rev-parse", "HEAD^2"], ""), change["head"]);
    assert!(
        fs::read_to_string(root.join("main.rs"))
            .unwrap()
            .contains("a+b")
    );
    post_message(&url, format!("确认合并 {id}")).await;
    timeout(Duration::from_secs(8),async {
        loop{
            let n:i64=db.query_row("SELECT COUNT(*) FROM entries WHERE kind='assistant' AND text LIKE '%禁止重复合并%'",[],|r|r.get(0)).unwrap();
            if n>0{break}
            tokio::time::sleep(Duration::from_millis(100)).await
        }
    }).await.unwrap();
    assert_eq!(git(&root, &["rev-parse", "HEAD"], ""), after);
}
