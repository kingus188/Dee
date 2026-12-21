use super::*;

// Keep terminal records only. Do not copy runtime tasks, request receipts, worker outputs,
// links to Daylight, pending deliveries, controls or scheduling data.
#[derive(Default)]
pub(super) struct History {
    items: Vec<(&'static str, Value)>,
    runs: Vec<Value>,
    verified: HashMap<i64, usize>,
}

fn ms(v: &Value) -> bool {
    v.as_i64()
        .is_some_and(|n| n > 0 && chrono::DateTime::from_timestamp_millis(n).is_some())
}
fn count(v: &Value) -> bool {
    v.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991)
}
fn safe(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        !s.trim().is_empty()
            && s.encode_utf16().count() <= 4000
            && !s.contains('\0')
            && !crate::personal::secret(s)
            && !s
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("[引用 teams")
    })
}

fn item(kind: &str, v: &Value, cid: i64) -> Option<Value> {
    if !safe(&v["text"]) {
        return None;
    }
    let mut out = json!({"id":v["id"],"status":v["status"],"text":v["text"]});
    if kind == "reminders" {
        if !v["id"].is_i64()
            || id(&v["id"]).is_err()
            || !ms(&v["at"])
            || !matches!(v["status"].as_str(), Some("fired" | "cancelled"))
        {
            return None;
        }
        out["at"] = v["at"].clone();
        return Some(out);
    }
    if !uuid(v["id"].as_str()?) || !ms(&v["createdAt"]) {
        return None;
    }
    out["createdAt"] = v["createdAt"].clone();
    match (kind, v["status"].as_str()?) {
        ("schedules", "completed" | "cancelled" | "failed")
            if count(&v["runs"])
                && count(&v["revision"])
                && (v["lastRunAt"].is_null() || ms(&v["lastRunAt"]))
                && count(&v["everyMinutes"]) =>
        {
            for key in ["runs", "lastRunAt", "revision", "everyMinutes"] {
                out[key] = v[key].clone();
            }
            out["nextAt"] = Value::Null;
        }
        ("background", "done" | "cancelled" | "failed") => {
            out["result"] = Value::Null;
            out["conversationId"] = Value::Null;
            if ms(&v["finishedAt"]) {
                out["finishedAt"] = v["finishedAt"].clone();
            }
        }
        ("goals", "completed" | "cancelled")
            if v["conversationId"] == cid && ms(&v["updatedAt"]) && ms(&v["deadlineAt"]) =>
        {
            for key in ["round", "revision", "maxRounds", "usedTokens"] {
                if !count(&v[key]) {
                    return None;
                }
                out[key] = v[key].clone();
            }
            for key in ["conversationId", "updatedAt", "deadlineAt"] {
                out[key] = v[key].clone();
            }
            out["criteria"] = if safe(&v["criteria"]) {
                v["criteria"].clone()
            } else {
                json!("")
            };
            out["summary"] = json!("");
            out["workers"] = json!([]);
            out["updates"] = json!([]);
            out["wakeAt"] = Value::Null;
            let mut history = Vec::new();
            for h in v["history"].as_array()? {
                if !count(&h["round"])
                    || !ms(&h["at"])
                    || !matches!(
                        h["action"].as_str(),
                        Some("continue" | "wait" | "ask" | "complete" | "blocked")
                    )
                {
                    return None;
                }
                let mut row = json!({"round":h["round"],"action":h["action"],"at":h["at"],"summary":"","evidence":[]});
                if matches!(
                    h["executionStatus"].as_str(),
                    Some("succeeded" | "failed" | "cancelled" | "interrupted")
                ) {
                    row["executionStatus"] = h["executionStatus"].clone();
                }
                history.push(row);
            }
            out["history"] = Value::Array(history);
        }
        _ => return None,
    }
    Some(out)
}

impl History {
    pub(super) fn read(db: &Connection, cid: i64) -> Db<Self> {
        let mut history = Self::default();
        for (kind, doc) in [
            ("reminders", "app.reminders"),
            ("schedules", "app.v3.schedules"),
            ("background", "app.v3.background"),
            ("goals", "app.personal-goals"),
        ] {
            let Some(state) = scoped_document(db, doc, (kind != "goals").then_some(cid))? else {
                continue;
            };
            for v in state["items"].as_array().ok_or(INVALID)? {
                if let Some(row) = item(kind, v, cid) {
                    history.items.push((kind, row));
                }
            }
        }
        if let Some(doc) = scoped_document(db, "app.executions", Some(cid))? {
            for r in doc["items"].as_array().ok_or(INVALID)? {
                let (Some(key), Some(task)) = (r["id"].as_str(), r["taskId"].as_str()) else {
                    continue;
                };
                let kind = match r["kind"].as_str() {
                    Some("schedule")
                        if key
                            .strip_prefix(&format!("schedule:{task}:"))
                            .is_some_and(|s| s.parse::<i64>().is_ok_and(|at| at > 0)) =>
                    {
                        "schedules"
                    }
                    Some("background") if key == format!("background:{task}") => "background",
                    _ => continue,
                };
                if r["conversationId"] != cid
                    || !matches!(r["status"].as_str(), Some("done" | "cancelled" | "failed"))
                    || !ms(&r["queuedAt"])
                    || !ms(&r["finishedAt"])
                    || !(r["startedAt"].is_null() || ms(&r["startedAt"]))
                    || !history
                        .items
                        .iter()
                        .any(|(k, i)| *k == kind && i["id"] == task && i["text"] == r["text"])
                {
                    continue;
                }
                let mut row = r.clone();
                row["verifiedResult"] = Value::Null;
                history.runs.push(row);
            }
        }
        Ok(history)
    }

    pub(super) fn goal(&self, id: &Value) -> bool {
        self.items
            .iter()
            .any(|(k, v)| *k == "goals" && v["id"] == *id)
    }

    // Never turn scheduled messages or generated reports into user speech.
    pub(super) fn automatic(&mut self, e: &Value, key: &str, answer: i64) -> bool {
        let Some([m]) = e["model"].as_array().map(Vec::as_slice) else {
            return false;
        };
        let Some(text) = m["content"].as_str() else {
            return false;
        };
        if m["role"] != "user"
            || !only(
                e,
                &["id", "conversationId", "kind", "byTaskId", "model", "data"],
            )
        {
            return false;
        }
        match e["kind"].as_str() {
            Some("pi.user") if e.get("data").is_none() => self.items.iter().any(|(k, v)| {
                *k == "reminders"
                    && v["status"] == "fired"
                    && key == format!("reminder:{}", v["id"])
                    && text == format!("[定时提醒] {}", v["text"].as_str().unwrap())
            }),
            Some("app.schedule-input") => {
                let Some(i) = self.runs.iter().position(|r| {
                    r["kind"] == "schedule"
                        && r["id"] == key
                        && r["answerId"] == answer
                        && e["data"] == json!({"scheduleId":r["taskId"],"at":e["data"]["at"]})
                        && ms(&e["data"]["at"])
                        && key
                            == format!(
                                "schedule:{}:{}",
                                r["taskId"].as_str().unwrap(),
                                e["data"]["at"]
                            )
                        && text == format!("[计划任务] {}", r["text"].as_str().unwrap())
                }) else {
                    return false;
                };
                self.verified.insert(answer, i).is_none()
            }
            Some("app.background-report") => self.items.iter().any(|(k, v)| {
                *k == "background"
                    && e["data"] == json!({"jobId":v["id"]})
                    && key == format!("background-report:{}", v["id"].as_str().unwrap())
                    && text
                        .starts_with(&format!("[后台任务结果] {}\n", v["text"].as_str().unwrap()))
            }),
            _ => false,
        }
    }

    pub(super) fn finish(&mut self, answer: i64, text: &str) {
        if let Some(i) = self.verified.remove(&answer) {
            let run = &mut self.runs[i];
            if run["status"] == "done" && run["result"] == text {
                run["verifiedResult"] = json!(text);
            }
        }
    }

    pub(super) fn write(self, tx: &Connection, cid: i64) -> Db<()> {
        if self.items.is_empty() {
            return Ok(());
        }
        if !tx.table_exists(None, "task_items")? {
            // tasks::init starts recovery in its own transaction. Obtain only its schema in isolation.
            let stage = Connection::open_in_memory()?;
            crate::tasks::init(&stage)?;
            let mut q=stage.prepare("SELECT sql FROM sqlite_schema WHERE type='table' AND name IN ('task_items','task_runs','task_reviews','task_requests') ORDER BY rowid")?;
            for sql in q.query_map([], |r| r.get::<_, String>(0))? {
                tx.execute_batch(&sql?)?;
            }
        }
        for (kind, row) in self.items {
            let key = row["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| row["id"].to_string());
            tx.execute(
                "INSERT INTO task_items(id,owner,kind,data,due) VALUES(?,?,?,?,NULL)",
                params![key, cid, kind, row.to_string()],
            )?;
        }
        for r in self.runs {
            let run = json!({"id":r["id"],"taskId":r["taskId"],"kind":r["kind"],"conversationId":cid,"text":r["text"],
                "queuedAt":r["queuedAt"],"startedAt":r["startedAt"],"finishedAt":r["finishedAt"],"status":r["status"],
                "result":r["verifiedResult"],"error":null});
            tx.execute(
                "INSERT INTO task_runs(id,task,data,expires) VALUES(?,?,?,NULL)",
                params![r["id"].as_str(), r["taskId"].as_str(), run.to_string()],
            )?;
        }
        Ok(())
    }
}
