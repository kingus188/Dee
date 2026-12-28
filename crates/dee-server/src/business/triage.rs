use super::*;
use crate::api::reply::{Reply, error};
use sha2::{Digest, Sha256};

impl Business {
    pub(crate) async fn teams_task(
        &self,
        item: &Value,
        current: impl Fn() -> Result<(), Reply>,
    ) -> Result<String, Reply> {
        self.save_teams_task(item, current)
            .await
            .map_err(|Error(status, msg)| error(status, msg))
    }

    async fn save_teams_task(
        &self,
        item: &Value,
        current: impl Fn() -> Result<(), Reply>,
    ) -> Result<String> {
        let source = item["id"].as_str().ok_or(INVALID)?;
        let key = format!("teams-triage:{:x}", Sha256::digest(source));
        let mut store = self.session().await?;
        let mut tx = store.begin().await?;
        tx.lock_daylight().await?;
        if let Write::Postgres(pg) = &mut tx {
            pg.query_one("SELECT pg_advisory_xact_lock(hashtextextended(current_schema() || ':daylight:action:' || $1,0))",&[&key]).await?;
        }
        let check = || {
            current().map_err(|(status, _)| Error(status, "Teams 来源状态已变化或无法核对，请刷新"))
        };
        check()?;
        let id = if let Some(previous) = daylight::pg_execution::receipt(&mut tx, &key).await? {
            let id = previous["value"].as_str().ok_or(DB_ERROR)?.to_owned();
            uuid::Uuid::parse_str(&id).map_err(|_| DB_ERROR)?;
            id
        } else {
            let task = task_fields(item);
            execute!(
                &mut tx,
                "INSERT INTO daylight_projects(id,name,description,color) VALUES ($1,'收件箱','','lavender') ON CONFLICT(id) DO NOTHING",
                &[&task["projectId"].as_str().ok_or(INVALID)?]
            );
            let saved = daylight::run(&mut tx, "create_task", &task).await?;
            let id = saved["id"].as_str().ok_or(DB_ERROR)?.to_owned();
            execute!(
                &mut tx,
                "INSERT INTO daylight_actions(key,result) VALUES($1,$2)",
                &[&key, &json!({"value":id}).to_string()],
            );
            id
        };
        check()?;
        tx.commit().await?;
        Ok(id)
    }
}

fn task_fields(item: &Value) -> Value {
    let mut description="由你确认创建的 Teams 跟进事项。原始消息正文未复制到任务中，回复或来源撤回不会自动完成或删除此任务。请核对原文后补充你自己的行动描述。".to_owned();
    if let Some(url) = item["sourceUrl"].as_str() {
        description.push_str(&format!("\n\n[查看 Teams 原始消息](<{}>)", url));
    }
    json!({"projectId":"00000000-0000-5000-8000-000000000001","title":item["suggestedTitle"],"description":description,"tags":["Teams"],"dueDate":null})
}

#[test]
fn triage_task_does_not_retain_message_or_sender() {
    let fields = task_fields(
        &json!({"suggestedTitle":"跟进 Teams 请求","text":"private","senderName":"private"}),
    );
    assert!(!fields.to_string().contains("private"));
    assert!(fields["dueDate"].is_null());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires local initdb and pg_ctl on PATH"]
async fn postgres_triage_rechecks_access_and_deduplicates_confirmations() {
    let (_cluster, url) = Business::test_postgres();
    let db = Business::open(&url).await.unwrap();
    let other = Business::open(&url).await.unwrap();
    check_triage(db, other).await;
}

#[tokio::test]
async fn sqlite_triage_rechecks_access_and_deduplicates_confirmations() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Business::sqlite(dir.path().join("business.sqlite")).unwrap();
    check_triage(open(), open()).await;
}

#[cfg(test)]
async fn check_triage(db: Business, other: Business) {
    let item =
        json!({"id":"triage-fixture","suggestedTitle":"确认 Teams 事项","text":"private content"});
    let checked = std::cell::Cell::new(false);
    let refused = db
        .teams_task(&item, || {
            if checked.replace(true) {
                Err(error(403, "revoked"))
            } else {
                Ok(())
            }
        })
        .await;
    assert_eq!(refused.unwrap_err().0, 403);
    let counts = async || {
        let sql =
            "SELECT (SELECT count(*) FROM daylight_tasks),(SELECT count(*) FROM daylight_actions)";
        match db.session().await.unwrap() {
            Session::Postgres(client) => {
                let row = client.query_one(sql, &[]).await.unwrap();
                (row.get::<_, i64>(0), row.get::<_, i64>(1))
            }
            Session::Sqlite(db) => db
                .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap(),
        }
    };
    assert_eq!(counts().await, (0, 0));
    let (one, two) = tokio::join!(
        db.teams_task(&item, || Ok(())),
        other.teams_task(&item, || Ok(()))
    );
    assert_eq!(one.unwrap(), two.unwrap());
    assert_eq!(counts().await, (1, 1));
}
