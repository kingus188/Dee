use crate::{
    api::reply::{Reply, error},
    business::Business,
    conversations,
    state::App,
    tasks,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const LOCAL_ERROR: &str = "无法读写待办执行记录";

fn request_key(task: &str, value: &Value) -> Result<String, Reply> {
    let request = match value {
        Value::Null => Uuid::new_v4().to_string(),
        Value::String(s) if s.is_empty() => Uuid::new_v4().to_string(),
        Value::String(s)
            if s.encode_utf16().count() <= 100
                && !matches!(s.as_str(), "__proto__" | "prototype" | "constructor") =>
        {
            s.clone()
        }
        _ => return Err(error(400, "requestId 无效")),
    };
    Ok(format!(
        "daylight:{:x}",
        Sha256::digest(format!("{task}:{request}"))
    ))
}

fn prompt(title: &str, notes: &str) -> String {
    let text = format!(
        "请处理这条待办，给出具体结果与仍需我确认的事项。\n待办：{title}\n备注（节选）：{notes}"
    );
    let mut remaining = 4000;
    text.chars()
        .take_while(|ch| {
            if ch.len_utf16() > remaining {
                return false;
            }
            remaining -= ch.len_utf16();
            true
        })
        .collect()
}

fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|_| rusqlite::Error::InvalidQuery)
}

fn enqueue(
    db: &Connection,
    direct: impl FnOnce() -> Result<i64, Reply>,
    task: &str,
    request: &str,
    text: String,
) -> Result<(Value, bool), Reply> {
    // SQLite commits the job before PG commits its receipt. Recover across owner changes.
    let previous = db
        .query_row(
            "SELECT i.data FROM task_requests q JOIN task_items i ON q.task=i.id
        WHERE q.operation='background' AND q.request=? LIMIT 1",
            [request],
            decode,
        )
        .optional()
        .map_err(crate::api::reply::failure)?;
    if let Some(item) = previous {
        if item["daylightTaskId"] != task {
            return Err(error(409, "执行请求标识冲突"));
        }
        return Ok((
            json!({"conversationId":item["conversationId"],"item":item}),
            false,
        ));
    }
    let owner = direct()?;
    let path = format!("/api/conversations/{owner}/background");
    let args = json!({"text":text,"daylightTaskId":task,"requestId":request});
    let (status, mut response) =
        tasks::dispatch(db, "POST", &path, &args).ok_or_else(|| error(500, LOCAL_ERROR))?;
    if status >= 400 {
        return Err((status, response));
    }
    response["conversationId"] = json!(owner);
    Ok((response, true))
}

fn history(db: &Connection, task: &str) -> rusqlite::Result<Reply> {
    let items = db
        .prepare(
            "SELECT r.data FROM task_runs r JOIN task_items i ON i.id=r.task
        JOIN conversations c ON c.id=i.owner WHERE c.removed=0 AND r.data->>'daylightTaskId'=?
        ORDER BY r.data->>'queuedAt' DESC,r.rowid DESC LIMIT 100",
        )?
        .query_map([task], decode)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((200, json!({"items":items})))
}

pub async fn dispatch(app: &App, method: &str, path: &str, b: &Value) -> Option<Reply> {
    let (task, op) = path
        .split('?')
        .next()?
        .strip_prefix("/api/daylight/tasks/")?
        .split_once('/')?;
    if !matches!((method, op), ("GET", "executions") | ("POST", "execute")) {
        return None;
    }
    if task.len() != 36 || Uuid::parse_str(task).is_err() {
        return Some(error(400, "无效的记录标识。"));
    }
    let Some(biz) = &app.business else {
        return Some(error(503, "未连接 PostgreSQL 业务数据库"));
    };
    if method == "GET" {
        if let Err(reply) = biz.check_daylight(task).await {
            return Some(reply);
        }
        return Some(history(&app.locked(), task).unwrap_or_else(crate::api::reply::failure));
    }
    if app.models.model().is_none() {
        return Some(error(409, "请先在服务器端配置模型并重启后台服务"));
    }
    let request = match request_key(task, &b["requestId"]) {
        Ok(key) => key,
        Err(reply) => return Some(reply),
    };
    Some(
        biz.start_daylight(task, &request, |title, notes| {
            let db = app.locked();
            enqueue(
                &db,
                || {
                    let (_, owner) = conversations::dispatch(
                        app,
                        &db,
                        "POST",
                        "/api/conversations/direct",
                        "",
                        &json!({}),
                        json!({}),
                    )
                    .map_err(crate::api::reply::failure)?;
                    owner["id"].as_i64().ok_or_else(|| error(500, LOCAL_ERROR))
                },
                task,
                &request,
                prompt(title, notes),
            )
        })
        .await,
    )
}

struct Pending {
    run: String,
    task: String,
    request: Option<String>,
}

fn pending(db: &Connection) -> rusqlite::Result<Vec<Pending>> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='daylight_pending')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch("CREATE INDEX IF NOT EXISTS daylight_history ON task_runs((data->>'daylightTaskId'),(data->>'queuedAt'))
        WHERE data->>'daylightTaskId' IS NOT NULL;
        CREATE INDEX IF NOT EXISTS daylight_request ON task_requests(request) WHERE operation='background';
        CREATE INDEX IF NOT EXISTS daylight_submission ON task_requests(task) WHERE operation='background';
        CREATE INDEX IF NOT EXISTS daylight_pending ON task_runs(id)
        WHERE data->>'status'='done' AND data->>'deliveryStatus'='unknown' AND data->>'daylightTaskId' IS NOT NULL AND data->>'deliveryChecked' IS NULL;")?;
    }
    db.prepare("SELECT r.id,r.data->>'daylightTaskId',q.request FROM task_runs r
        LEFT JOIN task_requests q ON q.task=r.task AND q.operation='background' AND q.request GLOB 'daylight:*'
        WHERE r.data->>'status'='done' AND r.data->>'deliveryStatus'='unknown' AND r.data->>'daylightTaskId' IS NOT NULL AND r.data->>'deliveryChecked' IS NULL
        ORDER BY r.id LIMIT 16")?.query_map([],|r|Ok(Pending{run:r.get(0)?,task:r.get(1)?,request:r.get(2)?}))?.collect()
}

fn acknowledge(db: &Connection, run: &str, status: &str) -> rusqlite::Result<bool> {
    Ok(db.execute("UPDATE task_runs SET data=json_set(data,'$.deliveryStatus',?,'$.deliveryChecked',1)
        WHERE id=? AND data->>'status'='done' AND data->>'deliveryStatus'='unknown' AND data->>'deliveryChecked' IS NULL",
        params![status,run])? == 1)
}

pub async fn reconcile(app: &App) -> Result<(), String> {
    let Some(biz) = &app.business else {
        return Ok(());
    };
    let batch = pending(&app.locked()).map_err(|_| LOCAL_ERROR)?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut changed = false;
    for item in batch {
        let status = tokio::time::timeout_at(deadline, deliver(biz, &item))
            .await
            .map_err(|_| "待办状态同步超时")??;
        changed |= acknowledge(&app.locked(), &item.run, status).map_err(|_| LOCAL_ERROR)?;
    }
    if changed {
        app.notify();
    }
    Ok(())
}

async fn deliver(biz: &Business, item: &Pending) -> Result<&'static str, String> {
    let status = biz
        .review_daylight(&item.task, &item.run, item.request.as_deref())
        .await?;
    Ok(match status.as_str() {
        Some("delivered") => "delivered",
        Some("not_applicable") => "not_applicable",
        // The old receipt lacks a delivery outcome. Do not repeat it on the next poll.
        _ => "unknown",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        conversations::init(&db).unwrap();
        db.execute(
            "INSERT INTO conversations(id,title,created_at) VALUES(7,'小 D','now')",
            [],
        )
        .unwrap();
        db
    }

    #[test]
    fn recover_queued_job_without_opening_another_owner() {
        let task = Uuid::new_v4().to_string();
        let key = request_key(&task, &json!("retry")).unwrap();
        assert_eq!(key.len(), 73);
        assert!(request_key(&task, &json!("constructor")).is_err());
        assert!(request_key(&task, &json!("😀".repeat(51))).is_err());
        let db = local();
        let (first, fresh) = enqueue(
            &db,
            || Ok(7),
            &task,
            &key,
            prompt("计划", &"😀".repeat(5000)),
        )
        .unwrap();
        assert!(fresh);
        assert!(
            first["item"]["text"]
                .as_str()
                .unwrap()
                .encode_utf16()
                .count()
                <= 4000
        );
        let replay = enqueue(
            &db,
            || panic!("must reuse existing owner"),
            &task,
            &key,
            "changed".into(),
        )
        .unwrap();
        assert_eq!(replay, (first, false));
        assert_eq!(
            history(&db, &task).unwrap().1["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let (run, _) = tasks::claim(&db).unwrap().unwrap();
        tasks::finish(&db, &run, Err("失败".into())).unwrap();
        assert!(pending(&db).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires local initdb and pg_ctl on PATH"]
    async fn postgres_execution_and_recovery() {
        let (_cluster, url) = Business::test_postgres();
        exercise_execution(Business::open(&url).await.unwrap()).await;
    }

    #[tokio::test]
    async fn sqlite_execution_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        exercise_execution(Business::sqlite(dir.path().join("business.sqlite")).unwrap()).await;
    }

    async fn exercise_execution(biz: Business) {
        let db = local();
        let missing = Uuid::new_v4().to_string();
        assert_eq!(
            biz.start_daylight(&missing, "key", |_, _| panic!("must not queue"))
                .await
                .0,
            409
        );
        let project = biz
            .tool("create_project", &json!({"name":"项目"}))
            .await
            .unwrap()
            .unwrap();
        let task = biz
            .tool(
                "create_task",
                &json!({"projectId":project["id"],"title":"任务"}),
            )
            .await
            .unwrap()
            .unwrap();
        let id = task["id"].as_str().unwrap();
        let status = async || {
            biz.tool("get_task", &json!({"id":id}))
                .await
                .unwrap()
                .unwrap()["status"]
                .clone()
        };
        let reset = async || {
            biz.tool("mark_task", &json!({"id":id,"status":"todo"}))
                .await
                .unwrap()
                .unwrap()
        };
        for manually_changed in [false, true] {
            let request = request_key(id, &Value::Null).unwrap();
            let first = biz
                .start_daylight(id, &request, |title, notes| {
                    enqueue(&db, || Ok(7), id, &request, prompt(title, notes))
                })
                .await;
            assert_eq!(first.0, 202);
            assert_eq!(first.1["conversationId"], 7);
            assert_eq!(status().await, "doing");
            assert_eq!(
                biz.start_daylight(id, &request, |_, _| panic!("duplicate"))
                    .await,
                first
            );
            let (run, _) = tasks::claim(&db).unwrap().unwrap();
            assert!(pending(&db).unwrap().is_empty());
            if manually_changed {
                reset().await;
            }
            tasks::finish(&db, &run, Ok("结果".into())).unwrap();
            let batch = pending(&db).unwrap();
            assert_eq!(batch.len(), 1);
            let result = deliver(&biz, &batch[0]).await.unwrap();
            assert_eq!(
                result,
                if manually_changed {
                    "not_applicable"
                } else {
                    "delivered"
                }
            );
            assert_eq!(
                status().await,
                if manually_changed { "todo" } else { "review" }
            );
            // Simulate a crash between the PG commit and SQLite acknowledgement.
            reset().await;
            assert_eq!(deliver(&biz, &batch[0]).await.unwrap(), result);
            assert_eq!(status().await, "todo");
            assert!(acknowledge(&db, &run, result).unwrap());
            assert!(!acknowledge(&db, &run, result).unwrap());
            assert!(pending(&db).unwrap().is_empty());
            assert_eq!(
                history(&db, id).unwrap().1["items"][0]["deliveryStatus"],
                result
            );
        }
    }
}
