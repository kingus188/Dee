use super::*;
use chrono::Utc;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use uuid::Uuid;

#[path = "pg_execution.rs"]
pub(super) mod pg_execution;

const INBOX: &str = "00000000-0000-5000-8000-000000000001";
pub(super) const COLORS: [&str; 5] = ["peach", "lavender", "mint", "sky", "rose"];
pub(super) const STATUSES: [&str; 4] = ["todo", "doing", "review", "done"];
pub(super) const PRIORITIES: [&str; 3] = ["low", "medium", "high"];
const MISSING: Error = Error(409, "任务已不存在，请刷新后重试。");

fn id(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| s.len() == 36 && Uuid::parse_str(s).is_ok())
        .ok_or(Error(400, "无效的记录标识。"))
}

fn text(v: &Value, limit: usize, required: bool) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            !s.contains('\0') && (!required || !s.trim().is_empty()) && s.chars().count() <= limit
        })
        .ok_or(Error(400, "文本不能为空或超出长度限制。"))
}

fn choice<'a>(v: &'a Value, allowed: &[&str], message: &'static str) -> Result<&'a str> {
    v.as_str()
        .filter(|s| allowed.contains(s))
        .ok_or(Error(400, message))
}

fn position(v: &Value) -> Result<f64> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .ok_or(Error(400, "无效的排序位置。"))
}

fn validate_lists(task: &Value) -> Result<()> {
    let limit = || Error(400, "最多 8 个标签、50 个子任务。");
    for tag in task["tags"]
        .as_array()
        .filter(|v| v.len() <= 8)
        .ok_or_else(limit)?
    {
        text(tag, 24, true)?;
    }
    let mut seen = HashSet::new();
    for item in task["checklist"]
        .as_array()
        .filter(|v| v.len() <= 50)
        .ok_or_else(limit)?
    {
        let key = text(&item["id"], 80, true)?;
        text(&item["title"], 160, true)?;
        if !item["done"].is_boolean() || !seen.insert(key) {
            return Err(Error(400, "子任务标识不能重复，完成状态必须为布尔值。"));
        }
    }
    Ok(())
}

async fn save_project(tx: &mut Write<'_>, p: &Value) -> Result<Value> {
    let key = id(&p["id"])?;
    let name = text(&p["name"], 60, true)?.trim();
    let description = text(&p["description"], 240, false)?.trim();
    let color = choice(&p["color"], &COLORS, "请选择有效的颜色。")?;
    let saved = execute!(tx,"INSERT INTO daylight_projects(id,name,description,color) VALUES ($1,$2,$3,$4)
        ON CONFLICT(id) DO UPDATE SET name=excluded.name,description=excluded.description,color=excluded.color
        WHERE daylight_projects.deleted_at IS NULL", &[&key,&name,&description,&color]);
    if saved == 0 {
        return Err(Error(409, "项目已删除，请刷新后重试。"));
    }
    Ok(json!({"id":key,"name":name,"description":description,"color":color}))
}

async fn save_task(tx: &mut Write<'_>, t: &Value) -> Result<Value> {
    let key = id(&t["id"])?;
    let project = id(&t["projectId"])?;
    let title = text(&t["title"], 160, true)?.trim();
    let description = t["description"]
        .as_str()
        .filter(|s| s.len() <= 8 * 1024 * 1024 && !s.contains('\0'))
        .ok_or(Error(400, "备注含图片不能超过 8 MiB。"))?
        .trim();
    let status = choice(&t["status"], &STATUSES, "请选择有效的任务状态。")?;
    let color = choice(&t["color"], &COLORS, "请选择有效的颜色。")?;
    let priority = choice(&t["priority"], &PRIORITIES, "请选择有效的优先级。")?;
    let due = match t.get("dueDate") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if date_valid(s) => Some(s.as_str()),
        _ => return Err(Error(400, "请选择有效的截止日期。")),
    };
    validate_lists(t)?;
    let created = integer(&t["createdAt"]).ok_or(Error(400, "无效的创建时间。"))?;
    let pos = position(&t["position"])?;
    // Position and creation time survive stale editor saves. Only moves reorder tasks.
    let saved = execute!(tx,"INSERT INTO daylight_tasks(id,project_id,title,description,status,priority,color,due_date,tags,checklist,created_at,position)
        SELECT $1,id,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12 FROM daylight_projects WHERE id=$2 AND deleted_at IS NULL
        ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,title=excluded.title,description=excluded.description,
        status=excluded.status,priority=excluded.priority,color=excluded.color,due_date=excluded.due_date,tags=excluded.tags,
        checklist=excluded.checklist WHERE daylight_tasks.deleted_at IS NULL",
        &[&key,&project,&title,&description,&status,&priority,&color,&due,&t["tags"].to_string(),&t["checklist"].to_string(),&created,&pos]);
    if saved == 0 {
        return Err(Error(409, "任务或所选项目已不存在，请刷新后重试。"));
    }
    get_task(tx, key).await
}

async fn projects(tx: &mut Write<'_>, key: Option<&str>) -> Result<Vec<Value>> {
    let tx = match tx {
        Write::Postgres(pg) => pg,
        Write::Sqlite(db) => {
            return sqlite::rows(
                db,
                "SELECT json_object('id',id,'name',name,'description',description,'color',color) FROM daylight_projects WHERE deleted_at IS NULL AND (?1 IS NULL OR id=?1) ORDER BY ordinal",
                key,
            );
        }
    };
    let rows = tx
        .query(
            "SELECT id,name,description,color FROM daylight_projects WHERE deleted_at IS NULL
        AND ($1::text IS NULL OR id=$1) ORDER BY ordinal",
            &[&key],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({"id":r.get::<_,&str>(0), "name":r.get::<_,&str>(1),
        "description":r.get::<_,&str>(2), "color":r.get::<_,&str>(3)})
        })
        .collect())
}

async fn tasks(tx: &mut Write<'_>, key: Option<&str>) -> Result<Vec<Value>> {
    let tx = match tx {
        Write::Postgres(pg) => pg,
        Write::Sqlite(db) => return sqlite::rows(
            db,
            "SELECT json_object('id',id,'projectId',project_id,'title',title,'description',description,
            'status',status,'priority',priority,'color',color,'dueDate',due_date,'tags',json(tags),'checklist',json(checklist),
            'createdAt',created_at,'position',position) FROM daylight_tasks
            WHERE deleted_at IS NULL AND (?1 IS NULL OR id=?1)
            AND project_id IN (SELECT id FROM daylight_projects WHERE deleted_at IS NULL)
            ORDER BY position,created_at DESC,id",
            key,
        ),
    };
    let rows = tx.query(r#"SELECT row_to_json(t) FROM (
        SELECT id,project_id AS "projectId",title,description,status,priority,color,due_date AS "dueDate",
        tags::json,checklist::json,created_at AS "createdAt",position FROM daylight_tasks
        WHERE deleted_at IS NULL AND ($1::text IS NULL OR id=$1)
        AND project_id IN (SELECT id FROM daylight_projects WHERE deleted_at IS NULL)
        ORDER BY position,created_at DESC,id) t"#, &[&key]).await?;
    rows.iter()
        .map(|r| r.try_get(0).map_err(Error::from))
        .collect()
}

async fn get_task(tx: &mut Write<'_>, key: &str) -> Result<Value> {
    tasks(tx, Some(key)).await?.pop().ok_or(MISSING)
}

fn list(mut tasks: Vec<Value>, args: &Value) -> Value {
    let offset = args.get("offset").and_then(integer).unwrap_or(0) as usize;
    let limit = args.get("limit").and_then(integer).unwrap_or(50) as usize;
    let query = args["query"].as_str().unwrap_or_default().to_lowercase();
    tasks.retain(|t| {
        ["projectId", "status"]
            .iter()
            .all(|k| args.get(*k).is_none_or(|v| *v == t[*k]))
            && (query.is_empty()
                || format!(
                    "{} {} {}",
                    t["title"].as_str().unwrap_or_default(),
                    t["description"].as_str().unwrap_or_default(),
                    t["tags"]
                )
                .to_lowercase()
                .contains(&query))
    });
    tasks.sort_by(|a, b| {
        b["createdAt"]
            .as_i64()
            .cmp(&a["createdAt"].as_i64())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    let page: Vec<_> = tasks
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|mut t| {
            if let Some(fields) = t.as_object_mut() {
                for key in ["description", "checklist", "position"] {
                    fields.remove(key);
                }
            }
            t
        })
        .collect();
    let next = offset
        .checked_add(limit)
        .filter(|n| page.len() == limit && *n <= u32::MAX as usize);
    json!({"tasks":page, "nextOffset":next})
}

fn merge(mut base: Value, patch: &Value) -> Result<Value> {
    // Tool schemas reject unknown fields, including replacement IDs.
    base.as_object_mut()
        .ok_or(DB_ERROR)?
        .extend(patch.as_object().ok_or(INVALID)?.clone());
    Ok(base)
}

fn new_task(args: &Value) -> Result<Value> {
    let now = Utc::now().timestamp_millis();
    merge(
        json!({"id":Uuid::new_v4().to_string(),"description":"","status":"todo","priority":"medium",
        "color":"lavender","dueDate":null,"tags":[],"checklist":[],"createdAt":now,"position":-now}),
        args,
    )
}

async fn todo(tx: &mut Write<'_>, args: &Value) -> Result<Value> {
    let text = args["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(INVALID)?;
    if args["action"] == "add" {
        execute!(tx,"INSERT INTO daylight_projects(id,name,description,color) VALUES ($1,'收件箱','','lavender')
            ON CONFLICT(id) DO NOTHING", &[&INBOX]);
        let task = new_task(
            &json!({"projectId":INBOX, "title":text.trim().chars().take(160).collect::<String>(), "description":text}),
        )?;
        save_task(tx, &task).await?;
        return Ok(json!(format!("已添加：{text}")));
    }
    let mut items = tasks(tx, None).await?;
    items.retain(|t| t["status"] != "done");
    let index = items
        .iter()
        .position(|t| t["title"] == text || t["description"] == text)
        .or_else(|| {
            items.iter().position(|t| {
                ["title", "description"]
                    .iter()
                    .any(|k| t[*k].as_str().is_some_and(|s| s.contains(text)))
            })
        });
    let Some(i) = index else {
        return Ok(json!(format!("没找到待办：{text}")));
    };
    items[i]["status"] = json!("done");
    save_task(tx, &items[i]).await?;
    Ok(json!(format!(
        "已完成：{}",
        items[i]["title"].as_str().ok_or(DB_ERROR)?
    )))
}

pub(super) async fn run(tx: &mut Write<'_>, action: &str, args: &Value) -> Result<Value> {
    match action {
        "execution_review" => pg_execution::review(tx, args).await,
        "check_daylight" => {
            get_task(tx, id(&args["id"])?).await?;
            Ok(Value::Null)
        }
        "snapshot" => {
            Ok(json!({"projects":projects(tx,None).await?, "tasks":tasks(tx,None).await?}))
        }
        "list_projects" => Ok(json!({"projects":projects(tx,None).await?})),
        "list_tasks" => Ok(list(tasks(tx, None).await?, args)),
        "get_task" => get_task(tx, id(&args["id"])?).await,
        "save_task" | "save_project" if !args.is_object() => {
            Err(Error(400, "请求必须包含任务或项目对象"))
        }
        "save_task" => save_task(tx, args).await,
        "save_project" => save_project(tx, args).await,
        "create_task" => save_task(tx, &new_task(args)?).await,
        "create_project" => {
            let p = merge(
                json!({"id":Uuid::new_v4().to_string(),"description":"","color":"lavender"}),
                args,
            )?;
            save_project(tx, &p).await
        }
        "update_project" => {
            let current = projects(tx, Some(id(&args["id"])?))
                .await?
                .pop()
                .ok_or(Error(409, "项目已不存在。"))?;
            save_project(tx, &merge(current, &args["changes"])?).await
        }
        "update_task" | "mark_task" | "mark_checklist_item" | "move_task" => {
            let key = id(&args["id"])?;
            let mut task = get_task(tx, key).await?;
            match action {
                "update_task" => task = merge(task, &args["changes"])?,
                "mark_checklist_item" => {
                    let item = task["checklist"]
                        .as_array_mut()
                        .ok_or(DB_ERROR)?
                        .iter_mut()
                        .find(|v| v["id"] == args["itemId"])
                        .ok_or(Error(409, "子任务已不存在。"))?;
                    item["done"] = args["done"].clone();
                }
                _ => {
                    task["status"] = args["status"].clone();
                    if let Some(value) = args.get("position") {
                        execute!(
                            tx,
                            "UPDATE daylight_tasks SET position=$1 WHERE id=$2",
                            &[&position(value)?, &key],
                        );
                    }
                }
            }
            save_task(tx, &task).await
        }
        "delete_task" | "delete_project" => {
            let key = id(&args["id"])?;
            let now = Utc::now().timestamp_millis();
            if action == "delete_project" {
                execute!(
                    tx,
                    "UPDATE daylight_tasks SET deleted_at=$1 WHERE project_id=$2 AND deleted_at IS NULL",
                    &[&now, &key]
                );
                execute!(
                    tx,
                    "UPDATE daylight_projects SET deleted_at=$1 WHERE id=$2 AND deleted_at IS NULL",
                    &[&now, &key],
                );
            } else {
                execute!(
                    tx,
                    "UPDATE daylight_tasks SET deleted_at=$1 WHERE id=$2 AND deleted_at IS NULL",
                    &[&now, &key],
                );
            }
            Ok(json!({"deleted":true,"id":key}))
        }
        "todo" => todo(tx, args).await,
        _ => Err(INVALID),
    }
}
