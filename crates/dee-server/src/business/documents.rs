use super::*;
use chrono::{SecondsFormat, Utc};
use tokio_postgres::Transaction;

pub(super) fn report_input(args: &Value) -> Result<(&str, Option<i64>)> {
    let markdown = args["markdown"]
        .as_str()
        .filter(|s| s.encode_utf16().count() <= 16000 && !s.contains('\0'))
        .ok_or(Error(400, "日报内容必须是 Markdown 文本，最多 16000 字符"))?;
    let revision = match args.get("revision") {
        Some(Value::Null) => None,
        _ => Some(
            integer(&args["revision"])
                .filter(|n| *n >= 1)
                .ok_or(Error(400, "日报版本不合法，请重新读取"))?,
        ),
    };
    Ok((markdown, revision))
}

pub(super) async fn reports(tx: &Transaction<'_>, action: &str, args: &Value) -> Result<Value> {
    if action == "list_daily_reports" {
        let rows = tx
            .query(
                r#"SELECT date,revision,"updatedAt" FROM daily_reports ORDER BY date DESC"#,
                &[],
            )
            .await?;
        return Ok(Value::Array(rows.iter().map(|r| json!({
            "date":r.get::<_,&str>(0), "revision":r.get::<_,i64>(1), "updatedAt":r.get::<_,&str>(2)
        })).collect()));
    }
    let date = args["date"]
        .as_str()
        .filter(|s| date_valid(s) && !s.starts_with('0'))
        .ok_or(Error(400, "日报日期必须是有效的 YYYY-MM-DD"))?;
    if action == "get_daily_report" {
        return Ok(tx
            .query_opt(
                "SELECT to_json(d) FROM daily_reports d WHERE date=$1",
                &[&date],
            )
            .await?
            .map_or(Value::Null, |row| row.get(0)));
    }
    let (markdown, revision) = report_input(args)?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let saved = match revision {
        None => {
            tx.query_opt(
                r#"INSERT INTO daily_reports(date,markdown,revision,"updatedAt")
            VALUES ($1,$2,1,$3) ON CONFLICT(date) DO NOTHING RETURNING to_json(daily_reports)"#,
                &[&date, &markdown, &now],
            )
            .await?
        }
        Some(rev) => {
            tx.query_opt(
                r#"UPDATE daily_reports SET markdown=$2,revision=revision+1,"updatedAt"=$3
            WHERE date=$1 AND revision=$4 RETURNING to_json(daily_reports)"#,
                &[&date, &markdown, &now, &rev],
            )
            .await?
        }
    };
    Ok(saved
        .ok_or(Error(
            409,
            "这篇日报已在其他页面更新。请先复制当前内容，再重新读取后合并。",
        ))?
        .get(0))
}

fn edit(memos: &mut Vec<Value>, revision: i64, args: &Value) -> Result<()> {
    let expected = integer(&args["base"]["revision"])
        .filter(|n| *n >= 0)
        .ok_or(Error(400, "笔记版本不合法，请重新读取"))?;
    let bad = || Error(400, "笔记索引或正文不合法，正文最多16000字符");
    let text = args["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0') && s.encode_utf16().count() <= 16000)
        .ok_or_else(bad)?;
    let index = match args.get("index") {
        Some(Value::Null) => None,
        _ => Some(
            integer(&args["index"])
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(bad)?,
        ),
    };
    if revision != expected {
        return Err(Error(409, "笔记已被其他页面修改，请重新读取后合并"));
    }
    if let Some(i) = index {
        *memos
            .get_mut(i)
            .ok_or(Error(400, "笔记不存在，请重新读取"))? = json!(text);
    } else {
        // Libraries imported above quota must still allow edits to existing notes.
        if memos.len() >= 1000
            || memos
                .iter()
                .filter_map(Value::as_str)
                .chain([text])
                .map(|s| s.encode_utf16().count())
                .sum::<usize>()
                > 128000
        {
            return Err(Error(
                400,
                "笔记总量已超过1000篇或128000字符，请先整理现有内容",
            ));
        }
        memos.push(json!(text));
    }
    Ok(())
}

pub(super) async fn notes(tx: &Transaction<'_>, action: &str, args: &Value) -> Result<Value> {
    let sql = if action == "edit_note" {
        "SELECT memos,revision FROM personal_notes WHERE id=1 FOR UPDATE"
    } else {
        "SELECT memos,revision FROM personal_notes WHERE id=1"
    };
    let row = tx.query_one(sql, &[]).await?;
    let mut memos: Value = row.try_get(0)?;
    let mut revision: i64 = row.try_get(1)?;
    if let Some(export) = prepare_notes(&mut memos, revision, action, args)? {
        return Ok(export);
    }
    if action == "edit_note" {
        revision = tx.query_one("UPDATE personal_notes SET memos=$1,revision=revision+1 WHERE id=1 RETURNING revision",
            &[&memos]).await?.try_get(0)?;
    }
    Ok(json!({"todos":[], "memos":memos, "revision":revision}))
}

pub(super) fn prepare_notes(
    memos: &mut Value,
    revision: i64,
    action: &str,
    args: &Value,
) -> Result<Option<Value>> {
    let items = memos
        .as_array_mut()
        .filter(|m| m.iter().all(Value::is_string))
        .ok_or(DB_ERROR)?;
    if action == "export_notes" {
        return Ok(Some(Value::String(
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n---\n\n"),
        )));
    }
    if action == "edit_note" {
        edit(items, revision, args)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_and_utf16_limits() {
        assert!(report_input(&json!({"markdown":""})).is_err());
        assert!(report_input(&json!({"revision":null,"markdown":"😀".repeat(8000)})).is_ok());
        assert!(report_input(&json!({"revision":1,"markdown":"😀".repeat(8001)})).is_err());
        let mut memos = vec![json!("old"); 1001];
        let mut args = json!({"text":" new ", "index":null, "base":{"revision":0}});
        assert_eq!(edit(&mut memos, 1, &args).unwrap_err().0, 409);
        assert_eq!(edit(&mut memos, 0, &args).unwrap_err().0, 400);
        args["index"] = json!(1);
        edit(&mut memos, 0, &args).unwrap();
        assert_eq!(memos[1], " new ");
        assert_eq!(memos[1000], "old");
    }
}
