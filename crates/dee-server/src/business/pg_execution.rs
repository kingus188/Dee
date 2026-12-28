use super::*;

type Reply = (u16, Value);

fn failure(Error(code, message): Error) -> Reply {
    (code, json!({"error":message}))
}

pub(in crate::business) async fn receipt(tx: &mut Write<'_>, key: &str) -> Result<Option<Value>> {
    let tx = match tx {
        Write::Postgres(pg) => pg,
        Write::Sqlite(db) => {
            let text: Option<String> = db
                .query_row(
                    "SELECT result FROM daylight_actions WHERE key=?1",
                    [key],
                    |r| r.get(0),
                )
                .optional()?;
            return text
                .map(|s| serde_json::from_str(&s).map_err(|_| DB_ERROR))
                .transpose();
        }
    };
    tx.query_opt(
        "SELECT result::json FROM daylight_actions WHERE key=$1",
        &[&key],
    )
    .await?
    .map(|row| row.try_get(0).map_err(Error::from))
    .transpose()
}

async fn record(tx: &mut Write<'_>, key: &str, result: Value) -> Result<()> {
    execute!(
        tx,
        "INSERT INTO daylight_actions(key,result) VALUES ($1,$2)",
        &[&key, &result.to_string()],
    );
    Ok(())
}

impl Business {
    pub(crate) async fn check_daylight(&self, task: &str) -> Result<(), Reply> {
        self.run("check_daylight", &json!({"id":task}))
            .await
            .map(|_| ())
            .map_err(failure)
    }

    pub(crate) async fn start_daylight(
        &self,
        task: &str,
        request: &str,
        queue: impl FnOnce(&str, &str) -> Result<(Value, bool), Reply>,
    ) -> Reply {
        let mut queued = false;
        let result: Result<Reply> = async {
            let mut store = self.session().await?;
            let mut tx = store.begin().await?;
            tx.lock_daylight().await?;
            let (title, description): (String, String) = match &mut tx {
                Write::Postgres(pg) => {
                    let row = pg
                        .query_opt(
                            "SELECT title,left(description,4000) FROM daylight_tasks
                        WHERE id=$1 AND deleted_at IS NULL AND project_id IN
                        (SELECT id FROM daylight_projects WHERE deleted_at IS NULL) FOR UPDATE",
                            &[&task],
                        )
                        .await?
                        .ok_or(MISSING)?;
                    (row.try_get(0)?, row.try_get(1)?)
                }
                Write::Sqlite(db) => db
                    .query_row(
                        "SELECT title,substr(description,1,4000) FROM daylight_tasks
                    WHERE id=?1 AND deleted_at IS NULL AND project_id IN
                    (SELECT id FROM daylight_projects WHERE deleted_at IS NULL)",
                        [task],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .ok_or(MISSING)?,
            };
            if let Some(previous) = receipt(&mut tx, request).await? {
                return Ok((202, previous["value"].clone()));
            }
            let (value, fresh) = match queue(&title, &description) {
                Ok(result) => result,
                Err(reply) => return Ok(reply),
            };
            queued = true;
            // A recovered SQLite submission may predate a user edit. Never restart its transition.
            let version: Option<String> = if fresh {
                execute!(
                    &mut tx,
                    "UPDATE daylight_tasks SET status='doing' WHERE id=$1 AND status='todo'",
                    &[&task]
                );
                Some(match &mut tx {
                    Write::Postgres(pg) => pg
                        .query_one(
                            "SELECT xmin::text FROM daylight_tasks WHERE id=$1",
                            &[&task],
                        )
                        .await?
                        .try_get(0)?,
                    Write::Sqlite(db) => db.query_row(
                        "SELECT CAST(version AS TEXT) FROM daylight_tasks WHERE id=?1",
                        [task],
                        |r| r.get(0),
                    )?,
                })
            } else {
                None
            };
            record(&mut tx, request, json!({"value":value,"version":version})).await?;
            tx.commit().await?;
            Ok((202, value))
        }
        .await;
        match result {
            Err(_) if queued => failure(Error(
                503,
                "后台任务已入队，待办状态同步未确认。请查看执行记录，重试时沿用原 requestId。",
            )),
            Err(error) => failure(error),
            Ok(reply) => reply,
        }
    }

    pub(crate) async fn review_daylight(
        &self,
        task: &str,
        run: &str,
        request: Option<&str>,
    ) -> Result<Value, String> {
        self.run(
            "execution_review",
            &json!({"id":task,"run":run,"request":request}),
        )
        .await
        .map_err(|e| e.1.to_owned())
    }
}

pub(super) async fn review(tx: &mut Write<'_>, args: &Value) -> Result<Value> {
    let task = id(&args["id"])?;
    let key = format!("execution-review:{}", args["run"].as_str().ok_or(INVALID)?);
    if let Some(existing) = receipt(tx, &key).await? {
        return Ok(existing["value"]["status"].clone());
    }
    // For Daylight submissions require the exact row version observed at launch.
    // Other linked background/schedule runs use the original todo/doing predicate.
    let request = args["request"].as_str();
    let launch = match request {
        Some(request) => receipt(tx, request).await?,
        None => None,
    };
    let version = launch.as_ref().and_then(|r| r["version"].as_str());
    let changed = match tx {
        Write::Sqlite(db) => db.execute(
            "UPDATE daylight_tasks SET status='review' WHERE id=?1 AND deleted_at IS NULL
            AND status IN ('todo','doing') AND (?2 OR CAST(version AS TEXT)=?3)
            AND project_id IN (SELECT id FROM daylight_projects WHERE deleted_at IS NULL)",
            rusqlite::params![task, request.is_none(), version],
        )? as u64,
        Write::Postgres(pg) => {
            pg.execute(
                "UPDATE daylight_tasks SET status='review' WHERE id=$1 AND deleted_at IS NULL
        AND status IN ('todo','doing') AND ($2 OR xmin::text=$3)
        AND project_id IN (SELECT id FROM daylight_projects WHERE deleted_at IS NULL)",
                &[&task, &request.is_none(), &version],
            )
            .await?
        }
    };
    let status = if changed == 1 {
        "delivered"
    } else {
        "not_applicable"
    };
    record(tx, &key, json!({"value":{"ok":true,"status":status}})).await?;
    Ok(json!(status))
}
