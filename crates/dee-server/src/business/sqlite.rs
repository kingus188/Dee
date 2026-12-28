use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        DB_ERROR
    }
}

pub(super) fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(db)
}

impl Business {
    pub(crate) fn sqlite(path: PathBuf) -> rusqlite::Result<Self> {
        connect(&path)?.execute_batch(include_str!("sqlite.sql"))?;
        Ok(Self::Sqlite(path))
    }
}

pub(super) fn notes(db: &Connection, action: &str, args: &Value) -> Result<Value> {
    let (text, mut revision): (String, i64) = db.query_row(
        "SELECT memos,revision FROM personal_notes WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut memos = serde_json::from_str(&text).map_err(|_| DB_ERROR)?;
    if let Some(export) = documents::prepare_notes(&mut memos, revision, action, args)? {
        return Ok(export);
    }
    if action == "edit_note" {
        revision = db.query_row(
            "UPDATE personal_notes SET memos=?1,revision=revision+1 WHERE id=1 RETURNING revision",
            [memos.to_string()],
            |r| r.get(0),
        )?;
    }
    Ok(json!({"todos":[],"memos":memos,"revision":revision}))
}

pub(super) fn reports(db: &Connection, action: &str, args: &Value) -> Result<Value> {
    if action == "list_daily_reports" {
        let mut stmt =
            db.prepare("SELECT date,revision,updatedAt FROM daily_reports ORDER BY date DESC")?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "date": r.get::<_,String>(0)?,
                "revision": r.get::<_,i64>(1)?,
                "updatedAt": r.get::<_,String>(2)?
            }))
        })?;
        return Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?));
    }
    let date = args["date"]
        .as_str()
        .filter(|s| date_valid(s) && !s.starts_with('0'))
        .ok_or(Error(400, "日报日期必须是有效的 YYYY-MM-DD"))?;
    if action == "save_daily_report" {
        let (markdown, revision) = documents::report_input(args)?;
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let changed = match revision {
            None => db.execute(
                "INSERT INTO daily_reports(date,markdown,revision,updatedAt)
                 VALUES (?1,?2,1,?3) ON CONFLICT(date) DO NOTHING",
                params![date, markdown, now],
            )?,
            Some(rev) => db.execute(
                "UPDATE daily_reports SET markdown=?2,revision=revision+1,updatedAt=?3
                 WHERE date=?1 AND revision=?4",
                params![date, markdown, now, rev],
            )?,
        };
        if changed == 0 {
            return Err(Error(
                409,
                "这篇日报已在其他页面更新。请先复制当前内容，再重新读取后合并。",
            ));
        }
    }
    let report = db
        .query_row(
            "SELECT markdown,revision,updatedAt FROM daily_reports WHERE date=?1",
            [date],
            |r| {
                Ok(json!({
                    "date": date,
                    "markdown": r.get::<_,String>(0)?,
                    "revision": r.get::<_,i64>(1)?,
                    "updatedAt": r.get::<_,String>(2)?
                }))
            },
        )
        .optional()?;
    Ok(report.unwrap_or(Value::Null))
}

pub(super) fn rows(db: &Connection, sql: &str, key: Option<&str>) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map([key], |r| r.get::<_, String>(0))?;
    rows.map(|row| serde_json::from_str(&row?).map_err(|_| DB_ERROR))
        .collect()
}
