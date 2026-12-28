use super::*;

#[test]
fn dates_and_tool_patch_boundaries() {
    assert!(date_valid("2028-02-29"));
    assert!(!date_valid("2027-02-29"));
    assert!(!date_valid("2028-2-9"));
    assert!(integer(&json!(9_007_199_254_740_992i64)).is_none());
    let tools = tools::definitions();
    let valid = |name: &str, args: Value| {
        let spec = tools.iter().find(|t| t["name"] == name).unwrap();
        tools::matches_schema(&spec["parameters"], &args)
    };
    let id = "22222222-2222-4222-8222-222222222222";
    assert!(valid(
        "update_task",
        json!({"id":id,"changes":{"dueDate":null}})
    ));
    for changes in [
        json!({}),
        json!({"id":id}),
        json!({"position":1}),
        json!({"title":null}),
        json!({"tags":[1]}),
    ] {
        assert!(!valid("update_task", json!({"id":id,"changes":changes})));
    }
    assert!(!valid("list_tasks", json!({"offset":-1})));
    assert!(!valid("list_tasks", json!({"limit":101})));
    assert!(!valid(
        "save_daily_report",
        json!({"date":"2028-02-29","markdown":""})
    ));
}

#[cfg(unix)]
impl Business {
    pub(crate) fn test_postgres() -> (impl Drop, String) {
        use std::process::Command;
        struct Cluster(tempfile::TempDir);
        impl Drop for Cluster {
            fn drop(&mut self) {
                let stopped = Command::new("pg_ctl")
                    .arg("-D")
                    .arg(self.0.path())
                    .args(["-m", "immediate", "-w", "stop"])
                    .status();
                assert!(
                    stopped.is_ok_and(|s| s.success()),
                    "failed to stop test database"
                );
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        assert!(
            Command::new("initdb")
                .args([
                    "-D",
                    &path,
                    "--no-sync",
                    "--no-locale",
                    "-E",
                    "UTF8",
                    "-U",
                    "dee",
                    "--auth-local=trust",
                    "--auth-host=reject"
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("pg_ctl")
                .args([
                    "-D",
                    &path,
                    "-l",
                    &format!("{path}/postgres.log"),
                    "-o",
                    "-c listen_addresses='' -c unix_socket_directories=.",
                    "-w",
                    "start"
                ])
                .status()
                .unwrap()
                .success()
        );
        (
            Cluster(dir),
            format!("host='{path}' user=dee dbname=postgres"),
        )
    }
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires local initdb and pg_ctl on PATH"]
async fn isolated_postgres() {
    let (_cluster, url) = Business::test_postgres();
    let db = Business::open(&url).await.unwrap();
    let other = Business::open(&url).await.unwrap();
    exercise_business(db, other).await;
}

#[tokio::test]
async fn isolated_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Business::sqlite(dir.path().join("business.sqlite")).unwrap();
    exercise_business(open(), open()).await;
}

async fn exercise_business(db: Business, other: Business) {
    let empty = json!({});
    let project = db
        .tool("create_project", &json!({"name":" 工作 "}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(project["name"], "工作");
    let item = json!({"id":"k","title":"检查","done":false});
    let mut task = db
        .tool(
            "create_task",
            &json!({"title":"测试","projectId":project["id"],
        "dueDate":"2028-02-29","tags":["Hello"],"checklist":[item]}),
        )
        .await
        .unwrap()
        .unwrap();
    let key = json!({"id":task["id"]});
    let post = async |path: &str, data: &Value| db.dispatch("POST", path, data).await;
    let get = |path| other.dispatch("GET", path, &empty);
    let move_task = json!({"id":task["id"],"status":"doing","position":12.5});
    assert_eq!(
        post("/api/daylight/tasks/move", &move_task)
            .await
            .unwrap()
            .0,
        200
    );
    task["position"] = json!(-1);
    assert_eq!(
        post("/api/daylight/tasks/save", &json!({"task":task}))
            .await
            .unwrap()
            .0,
        200
    );
    let task = &get("/api/daylight?x=1").await.unwrap().1["tasks"][0];
    assert_eq!(task["position"], 12.5);
    assert_eq!(task["dueDate"], "2028-02-29");
    let invalid = json!({"id":task["id"],"status":"invalid","position":100});
    assert_eq!(
        post("/api/daylight/tasks/move", &invalid).await.unwrap().0,
        400
    );
    assert_eq!(
        db.tool("get_task", &key).await.unwrap().unwrap()["position"],
        12.5
    );
    let bad = json!({"id":task["id"],"changes":{"checklist":[item,item]}});
    assert!(db.tool("update_task", &bad).await.unwrap().is_err());
    let check = json!({"id":task["id"],"itemId":"k","done":true});
    let checked = db
        .tool("mark_checklist_item", &check)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checked["checklist"][0]["done"], true);
    let page = db
        .tool("list_tasks", &json!({"query":"HELLO","limit":1}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page["nextOffset"], 1);
    assert!(page["tasks"][0].get("description").is_none());
    assert_eq!(
        post("/api/daylight/projects/delete", &project)
            .await
            .unwrap()
            .0,
        200
    );
    assert_eq!(
        post("/api/daylight/projects/save", &json!({"project":project}))
            .await
            .unwrap()
            .0,
        409
    );
    assert!(db.tool("get_task", &key).await.unwrap().is_err());
    assert_eq!(
        get("/api/daylight").await.unwrap().1,
        json!({"tasks":[],"projects":[]})
    );
    for action in ["add", "done"] {
        db.tool("todo", &json!({"action":action,"text":"发日报"}))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        get("/api/daylight").await.unwrap().1["tasks"][0]["status"],
        "done"
    );
    let report = "/api/daily-reports/2028-02-29";
    assert_eq!(get(report).await.unwrap().1, Value::Null);
    let first = json!({"revision":null,"markdown":"# 初稿"});
    let (a, b) = tokio::join!(post(report, &first), other.dispatch("POST", report, &first));
    let mut statuses = [a.unwrap().0, b.unwrap().0];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    let next = json!({"revision":1,"date":"2028-02-29","markdown":"# 完成"});
    assert_eq!(
        db.tool("save_daily_report", &next).await.unwrap().unwrap()["revision"],
        2
    );
    assert_eq!(get(report).await.unwrap().1["markdown"], "# 完成");
    assert_eq!(get("/api/daily-reports").await.unwrap().1[0]["revision"], 2);
    let note = json!({"base":{"revision":0},"index":null,"text":"# A"});
    assert_eq!(post("/api/notes", &note).await.unwrap().0, 200);
    assert_eq!(
        other.dispatch("POST", "/api/notes", &note).await.unwrap().0,
        409
    );
    let second = json!({"base":{"revision":1},"index":null,"text":"正文"});
    db.tool("edit_note", &second).await.unwrap().unwrap();
    assert_eq!(
        get("/api/notes/export.md").await.unwrap().1,
        "# A\n\n---\n\n正文"
    );
}
