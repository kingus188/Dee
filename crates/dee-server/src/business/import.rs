use super::*;
use crate::legacy::business as old;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};
use tokio_postgres::Transaction;

const COLLISION: Error = Error(409, "源 Daylight 数据与现有记录冲突，导入已回滚。");
const BAD: Error = Error(400, "旧版业务数据格式不合法，导入已回滚。");

#[derive(Default, serde::Serialize)]
struct Counts {
    projects: u64,
    tasks: u64,
    reports: usize,
    memos: usize,
    actions: u64,
}

impl Business {
    // Explicit offline command only. Never run as a side effect of opening the store.
    pub(crate) async fn import_legacy(&self, dir: &Path) -> Result<Value, String> {
        let board = old::source(dir, "daylight.sqlite")?;
        let agent = old::source(dir, "agent.sqlite")?;
        if board.is_none() && agent.is_none() {
            return Err("旧版目录缺少 daylight.sqlite 或 agent.sqlite".into());
        }
        self.transfer(board.as_deref(), agent.as_deref())
            .await
            .map_err(|e| e.1.to_owned())
    }

    async fn transfer(&self, board: Option<&str>, agent: Option<&str>) -> Result<Value> {
        let mut client = self.client.lock().await;
        if client.is_closed() {
            *client = connect(&self.config).await?;
        }
        let tx = client.transaction().await?;
        let mut counts = Counts::default();
        tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended(current_schema() || ':daylight:mutations',0))",&[]).await?;
        if let Some(path) = board {
            let marker = format!("sqlite:{path}");
            if !marked(&tx, &marker).await? {
                let data = old::board(path).map_err(|msg| Error(400, msg))?;
                copy_board(&tx, data, &mut counts).await?;
                mark(&tx, &marker).await?;
            }
        }
        if let Some(path) = agent {
            tx.query_one(
                "SELECT pg_advisory_xact_lock(hashtext('daily_report_imports'), hashtext($1))",
                &[&path],
            )
            .await?;
            let reports = tx
                .query_opt(
                    "SELECT 1 FROM daily_report_imports WHERE source=$1",
                    &[&path],
                )
                .await?
                .is_none();
            let data = old::agent(path, reports).map_err(|msg| Error(400, msg))?;
            if let Some(rows) = data.reports {
                counts.reports = rows.len();
                for (date, markdown, revision, updated) in rows {
                    if !date_valid(&date)
                        || date.starts_with('0')
                        || !(1..=9_007_199_254_740_991).contains(&revision)
                    {
                        return Err(BAD);
                    }
                    let matched = tx.execute(r#"INSERT INTO daily_reports AS r(date,markdown,revision,"updatedAt") VALUES ($1,$2,$3,$4)
                        ON CONFLICT(date) DO UPDATE SET date=r.date WHERE r.markdown=$2 AND r.revision=$3 AND r."updatedAt"=$4"#,
                        &[&date,&markdown,&revision,&updated]).await?;
                    if matched == 0 {
                        return Err(Error(409, "日报导入冲突，导入已回滚。"));
                    }
                }
                tx.execute(
                    "INSERT INTO daily_report_imports(source,imported_at) VALUES ($1,$2)",
                    &[&path, &chrono::Utc::now().timestamp_millis()],
                )
                .await?;
            }
            if !data.memos.is_empty() {
                tx.query_one("SELECT id FROM personal_notes WHERE id=1 AND jsonb_typeof(memos)='array' FOR UPDATE",&[]).await?;
                for (source, memos) in data.memos {
                    if tx.execute("INSERT INTO personal_note_imports(source) VALUES ($1) ON CONFLICT DO NOTHING",&[&source]).await? == 0 {continue;}
                    counts.memos += memos
                        .as_array()
                        .filter(|a| a.iter().all(Value::is_string))
                        .ok_or(BAD)?
                        .len();
                    tx.execute("UPDATE personal_notes SET memos=memos || $1::jsonb,revision=revision+1 WHERE id=1",&[&memos]).await?;
                }
            }
            for (cid, notes) in data.notes {
                copy_todos(&tx, cid, &notes, &mut counts).await?;
            }
        }
        tx.commit().await?;
        Ok(json!(counts))
    }
}

async fn marked(tx: &Transaction<'_>, source: &str) -> Result<bool> {
    Ok(tx
        .query_opt("SELECT 1 FROM daylight_imports WHERE source=$1", &[&source])
        .await?
        .is_some())
}

async fn mark(tx: &Transaction<'_>, source: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO daylight_imports(source,imported_at) VALUES ($1,$2) ON CONFLICT DO NOTHING",
        &[&source, &chrono::Utc::now().timestamp_millis()],
    )
    .await?;
    Ok(())
}

fn bounded(value: &Value, limit: usize, required: bool) -> bool {
    value
        .as_str()
        .is_some_and(|s| (!required || !s.trim().is_empty()) && s.chars().count() <= limit)
}

fn valid_id(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 36 && uuid::Uuid::parse_str(s).is_ok())
}

fn valid_task(t: &Value) -> bool {
    let mut seen = HashSet::new();
    valid_id(&t["id"])
        && valid_id(&t["project_id"])
        && bounded(&t["title"], 160, true)
        && t["description"]
            .as_str()
            .is_some_and(|s| s.len() <= 8 * 1024 * 1024)
        && t["color"]
            .as_str()
            .is_some_and(|s| daylight::COLORS.contains(&s))
        && t["status"]
            .as_str()
            .is_some_and(|s| daylight::STATUSES.contains(&s))
        && t["priority"]
            .as_str()
            .is_some_and(|s| daylight::PRIORITIES.contains(&s))
        && (t["due_date"].is_null() || t["due_date"].as_str().is_some_and(date_valid))
        && integer(&t["created_at"]).is_some()
        && t["position"].is_number()
        && t["tags"]
            .as_array()
            .is_some_and(|a| a.len() <= 8 && a.iter().all(|v| bounded(v, 24, true)))
        && t["checklist"].as_array().is_some_and(|a| {
            a.len() <= 50
                && a.iter().all(|v| {
                    bounded(&v["id"], 80, true)
                        && seen.insert(v["id"].as_str())
                        && bounded(&v["title"], 160, true)
                        && v["done"].is_boolean()
                })
        })
}

async fn copy_board(tx: &Transaction<'_>, data: old::Board, counts: &mut Counts) -> Result<()> {
    for p in data.projects {
        if !valid_id(&p["id"])
            || !bounded(&p["name"], 60, true)
            || !bounded(&p["description"], 240, false)
            || !p["color"]
                .as_str()
                .is_some_and(|s| daylight::COLORS.contains(&s))
        {
            return Err(BAD);
        }
        let added = tx.execute("INSERT INTO daylight_projects(id,name,description,color,deleted_at)
            SELECT id,name,description,color,deleted_at FROM jsonb_populate_record(NULL::daylight_projects,$1)
            ON CONFLICT(id) DO NOTHING",&[&p]).await?;
        if added == 0
            && tx
                .query_opt(
                    "SELECT 1 FROM daylight_projects p WHERE id=($1::jsonb->>'id')
            AND to_jsonb(p)-'ordinal'=$1",
                    &[&p],
                )
                .await?
                .is_none()
        {
            return Err(COLLISION);
        }
        counts.projects += added;
    }
    for t in data.tasks {
        if !valid_task(&t) {
            return Err(BAD);
        }
        let added = tx.execute("INSERT INTO daylight_tasks(id,project_id,title,description,status,priority,color,due_date,tags,checklist,created_at,deleted_at,position)
            SELECT id,project_id,title,description,status,priority,color,due_date,tags,checklist,created_at,deleted_at,position
            FROM jsonb_populate_record(NULL::daylight_tasks,$1) ON CONFLICT(id) DO NOTHING",&[&t]).await?;
        // Existing TS rows store JSON as text. Compare structure, including soft deletion.
        if added == 0 && tx.query_opt("SELECT 1 FROM daylight_tasks t WHERE id=($1::jsonb->>'id')
            AND to_jsonb(t) || jsonb_build_object('tags',tags::jsonb,'checklist',checklist::jsonb) = $1",&[&t]).await?.is_none() {
            return Err(COLLISION);
        }
        counts.tasks += added;
    }
    for (source, at) in data.imports {
        if tx
            .execute(
                "INSERT INTO daylight_imports AS i(source,imported_at) VALUES ($1,$2)
            ON CONFLICT(source) DO UPDATE SET source=i.source WHERE i.imported_at=$2",
                &[&source, &at],
            )
            .await?
            == 0
        {
            return Err(COLLISION);
        }
    }
    for (key, result) in data.actions {
        if !result.is_object() {
            return Err(BAD);
        }
        let added = tx
            .execute(
                "INSERT INTO daylight_actions(key,result) VALUES ($1,$2) ON CONFLICT DO NOTHING",
                &[&key, &result.to_string()],
            )
            .await?;
        if added == 0
            && tx
                .query_opt(
                    "SELECT 1 FROM daylight_actions WHERE key=$1 AND result::jsonb=$2",
                    &[&key, &result],
                )
                .await?
                .is_none()
        {
            return Err(COLLISION);
        }
        counts.actions += added;
    }
    Ok(())
}

// Preserve the TS SHA-256 hex replacement, including its fixed variant nibble.
fn stable_id(key: &str) -> String {
    let hash = Sha256::digest(key.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    bytes[6] = 0x50 | (bytes[6] & 15);
    bytes[8] = 0x80 | (bytes[8] & 15);
    uuid::Uuid::from_bytes(bytes).to_string()
}

async fn copy_todos(
    tx: &Transaction<'_>,
    cid: i64,
    notes: &Value,
    counts: &mut Counts,
) -> Result<()> {
    let todos = notes["todos"].as_array().ok_or(BAD)?;
    let marker = format!("legacy:{cid}");
    if !todos.is_empty() && !marked(tx, &marker).await? {
        let project = stable_id(&format!("legacy-project:{cid}"));
        counts.projects+=tx.execute("INSERT INTO daylight_projects(id,name,description,color) VALUES ($1,$2,'从原待办列表迁入','lavender') ON CONFLICT DO NOTHING",
            &[&project,&format!("历史待办 · {cid}")]).await?;
        for (i, todo) in todos.iter().enumerate() {
            let text = todo["text"]
                .as_str()
                .filter(|s| s.len() <= 8 * 1024 * 1024)
                .ok_or(BAD)?;
            let status = if todo["done"].as_bool().ok_or(BAD)? {
                "done"
            } else {
                "todo"
            };
            let mut title: String = text.trim().chars().take(160).collect();
            if title.is_empty() {
                title = "未命名待办".into();
            }
            let id = stable_id(&format!("legacy-task:{cid}:{i}"));
            counts.tasks+=tx.execute("INSERT INTO daylight_tasks(id,project_id,title,description,status,priority,color,tags,checklist,created_at,position,deleted_at)
                SELECT $1,id,$3,$4,$5,'medium','lavender','[]','[]',0,$6,deleted_at FROM daylight_projects WHERE id=$2 ON CONFLICT DO NOTHING",
                &[&id,&project,&title,&text,&status,&(i as f64)]).await?;
        }
        mark(tx, &marker).await?;
    }
    if let Some(applied) = notes.get("applied") {
        for (call, value) in applied.as_object().ok_or(BAD)? {
            let s = value.as_str().ok_or(BAD)?;
            if ["已添加：", "已完成：", "没找到待办："]
                .iter()
                .any(|p| s.starts_with(p))
            {
                counts.actions+=tx.execute("INSERT INTO daylight_actions(key,result) VALUES ($1,$2) ON CONFLICT DO NOTHING",
                    &[&format!("tool:{call}"),&json!({"value":s}).to_string()]).await?;
            }
        }
    }
    Ok(())
}
