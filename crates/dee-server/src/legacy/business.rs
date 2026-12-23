use super::*;
use std::collections::BTreeMap;

pub(crate) fn source(dir: &Path, name: &str) -> Result<Option<String>, String> {
    let path = dir.join(name);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() => (),
        _ => return Err(OFFLINE.into()),
    }
    let canonical = fs::canonicalize(path).map_err(|_| OFFLINE)?;
    Ok(Some(canonical.to_str().ok_or(OFFLINE)?.to_owned()))
}

// Reject views and virtual tables in place of migration inputs.
fn table(db: &Connection, name: &str) -> Db<bool> {
    let mut stmt = db.prepare(
        "SELECT type FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE",
    )?;
    match stmt.query([name])?.next()? {
        None => Ok(false),
        Some(r) if r.get::<_, String>(0)? == "table" => Ok(true),
        _ => Err(INVALID),
    }
}

fn rows<T>(
    db: &Connection,
    sql: &str,
    parse: impl FnMut(&rusqlite::Row<'_>) -> Db<T>,
) -> Db<Vec<T>> {
    db.prepare(sql)?.query_map([], parse)?.collect()
}

#[derive(Default)]
pub(crate) struct Board {
    pub projects: Vec<Value>,
    pub tasks: Vec<Value>,
    pub imports: Vec<(String, i64)>,
    pub actions: Vec<(String, Value)>,
}

pub(crate) fn board(path: &str) -> Result<Board, &'static str> {
    read_offline(Path::new(path), |db| {
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if !(0..=3).contains(&version) || !table(db, "projects")? || !table(db, "tasks")? {
            return Err(INVALID);
        }
        let deleted = if version == 1 { "NULL" } else { "deleted_at" };
        let position = if matches!(version, 1 | 2) {
            "-created_at"
        } else {
            "position"
        };
        let projects = rows(
            db,
            &format!("SELECT id,name,description,color,{deleted} FROM projects ORDER BY rowid"),
            |r| {
                Ok(
                    json!({"id":r.get::<_,String>(0)?, "name":r.get::<_,String>(1)?,
                "description":r.get::<_,String>(2)?, "color":r.get::<_,String>(3)?,
                "deleted_at":r.get::<_,Option<i64>>(4)?}),
                )
            },
        )?;
        let tasks = rows(
            db,
            &format!(
                "SELECT id,project_id,title,description,status,priority,color,due_date,
            tags,checklist,created_at,{deleted},{position} FROM tasks ORDER BY rowid"
            ),
            |r| {
                Ok(
                    json!({"id":r.get::<_,String>(0)?, "project_id":r.get::<_,String>(1)?,
                "title":r.get::<_,String>(2)?, "description":r.get::<_,String>(3)?,
                "status":r.get::<_,String>(4)?, "priority":r.get::<_,String>(5)?,
                "color":r.get::<_,String>(6)?, "due_date":r.get::<_,Option<String>>(7)?,
                "tags":parse(r,8)?, "checklist":parse(r,9)?, "created_at":r.get::<_,i64>(10)?,
                "deleted_at":r.get::<_,Option<i64>>(11)?, "position":r.get::<_,f64>(12)?}),
                )
            },
        )?;
        let mut board = Board {
            projects,
            tasks,
            ..Board::default()
        };
        if table(db, "daylight_imports")? {
            board.imports = rows(db, "SELECT source,imported_at FROM daylight_imports", |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        }
        if table(db, "daylight_actions")? {
            board.actions = rows(db, "SELECT key,result FROM daylight_actions", |r| {
                Ok((r.get(0)?, parse(r, 1)?))
            })?;
        }
        Ok(board)
    })
}

#[derive(Default)]
pub(crate) struct Agent {
    pub reports: Option<Vec<(String, String, i64, String)>>,
    pub memos: Vec<(String, Value)>,
    pub notes: BTreeMap<i64, Value>,
}

pub(crate) fn agent(path: &str, reports: bool) -> Result<Agent, &'static str> {
    read_offline(Path::new(path), |db| {
        let mut agent = Agent::default();
        if reports && table(db, "daily_reports")? {
            agent.reports = Some(rows(
                db,
                "SELECT date,markdown,revision,updatedAt FROM daily_reports ORDER BY date",
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?);
        }
        if !table(db, "documents")? && !table(db, "durable_schema")? {
            return Ok(agent);
        }
        for name in [
            "documents",
            "durable_schema",
            "document_revisions",
            "conversations",
        ] {
            if !table(db, name)? {
                return Err(INVALID);
            }
        }
        if !exists(
            db,
            "SELECT 1 FROM durable_schema WHERE singleton=1 AND version=1",
            [],
        )? {
            return Err(INVALID);
        }
        // migrateLegacyTodos scans all conversations, including ones outside app.index.
        let mut stmt = db.prepare(
            r#"SELECT d.id,d.owner_id,d.created_at,d.record,d.scope_kind,d.family,d.key_value,d.kind
            FROM documents d JOIN conversations c ON c.id=d.owner_id
            WHERE d.retired_at IS NULL AND (d.kind='"app.notes"' OR d.record->>'kind'='app.notes')
            ORDER BY d.owner_id"#,
        )?;
        let mut docs = stmt.query([])?;
        while let Some(r) = docs.next()? {
            let doc: i64 = r.get(0)?;
            let cid: i64 = r.get(1)?;
            let created: i64 = r.get(2)?;
            if !(0..=9_007_199_254_740_991).contains(&cid)
                || parse(r, 3)?
                    != json!({"id":doc,"kind":"app.notes","scope":{"kind":"conversation","conversationId":cid},
                    "createdAt":created,"history":"rewindable","fork":"asOf"})
                || r.get::<_, String>(4)? != "conversation"
                || r.get::<_, i64>(5)? != 0
                || r.get::<_, String>(6)? != "\"\""
                || r.get::<_, String>(7)? != "\"app.notes\""
                || agent
                    .notes
                    .insert(cid, materialize(db, doc, created)?)
                    .is_some()
            {
                return Err(INVALID);
            }
        }
        // Personal notes follow index order, including archives, excluding removed conversations.
        if let Some(idx) = document(db, "app.index")? {
            let mut seen = HashSet::new();
            for item in idx["items"].as_array().ok_or(INVALID)? {
                let cid = id(&item["id"])?;
                if !item["id"].is_i64() || !seen.insert(cid) {
                    return Err(INVALID);
                }
                if let Some(notes) = agent.notes.get_mut(&cid) {
                    let memos = notes.get_mut("memos").ok_or(INVALID)?.take();
                    if !memos.as_array().ok_or(INVALID)?.is_empty() {
                        let created = valid_time(&item["createdAt"]).ok_or(INVALID)?;
                        agent.memos.push((json!([cid, created]).to_string(), memos));
                    }
                }
            }
        }
        Ok(agent)
    })
}
