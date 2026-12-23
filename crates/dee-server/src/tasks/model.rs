use super::*;

pub fn tools() -> Vec<Value> {
    fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
        json!({"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    }
    let text = json!({"type":"string","minLength":1});
    let int = json!({"type":"integer","minimum":1});
    let link = json!({"type":"string","format":"uuid"});
    let investigation_id = json!({"id":{"type":"string","pattern":"^[0-9a-f]{12}$"}});
    vec![
        spec(
            "remind_me",
            "仅按用户指示设置 0.25 到 1440 分钟后的提醒。",
            json!({"text":text,"minutes":{"type":"number"}}),
            &["text", "minutes"],
        ),
        spec(
            "schedule_task",
            "仅按用户指示计划任务。指定分钟延迟或日历时间 HH:mm 和 IANA 时区。周一为 1。",
            json!({"text":text,"minutesFromNow":{"type":"number"},"everyMinutes":{"type":"number"},"daylightTaskId":link,
            "calendar":{"type":"object","properties":{"kind":{"type":"string","enum":["daily","weekly","monthly"]},"time":text,"timeZone":text,"weekdays":{"type":"array","items":int},"monthDay":int},"required":["kind","time","timeZone"],"additionalProperties":false}}),
            &["text"],
        ),
        spec(
            "delegate_background",
            "仅按用户指示创建独立后台任务。",
            json!({"text":{"type":"string","minLength":1,"maxLength":4000},"daylightTaskId":link}),
            &["text"],
        ),
        spec(
            "investigate_issue",
            &format!(
                "按用户明确要求在白名单仓库执行任务。可用仓库：{}。仅定位问题选 inspect。仅当用户明确要求修改、修复或开发且指明仓库时选 develop，使用已提交源码的隔离副本，在本地新分支记录修改，禁止自动合并或推送。",
                investigate::names()
            ),
            json!({"repo":text,"kind":{"type":"string","enum":["fix","feature"]},
                   "problem":{"type":"string","minLength":1,"maxLength":4000},
                   "mode":{"type":"string","enum":["inspect","develop"]},
                   "agent":{"type":"string","enum":["codex","claude"],"description":"默认使用服务器 Codex，Claude 需要管理员显式配置"}}),
            &["repo", "kind", "problem"],
        ),
        spec(
            "investigation_status",
            "查看本会话调查或开发进度、分支与测试结果，先展示报告供用户审阅。",
            investigation_id.clone(),
            &["id"],
        ),
        spec(
            "merge_investigation",
            "不能代表用户授权。请用户在原会话单独回复「确认合并 任务ID」，服务端将直接校验执行。",
            investigation_id,
            &["id"],
        ),
        spec(
            "start_goal",
            "仅按用户指示创建只读委托，结果须由用户验收。",
            json!({"text":text,"criteria":text,"maxRounds":{"type":"integer","minimum":1,"maximum":24},"maxMinutes":{"type":"integer","minimum":1,"maximum":1440}}),
            &["text", "criteria"],
        ),
        spec("list_goals", "读取个人委托进度和版本。", json!({}), &[]),
        spec(
            "control_goal",
            "按用户指示控制委托。resume 必须带 input，仅在用户明确验收后 accept。",
            json!({"id":text,"revision":int,"action":{"type":"string","enum":["resume","cancel","accept"]},"input":text}),
            &["id", "revision", "action"],
        ),
    ]
}

pub fn tool(db: &Connection, name: &str, args: &Value, id: i64) -> Option<Result<Value, String>> {
    if name == "goal_checkpoint" {
        return Some(Err("仅当前委托执行者可提交检查点".into()));
    }
    let spec = tools().into_iter().find(|t| t["name"] == name)?;
    let schema = &spec["parameters"];
    let fields = &schema["properties"];
    if !args.as_object().is_some_and(|obj| {
        schema["required"]
            .as_array()
            .is_some_and(|keys| keys.iter().all(|key| obj.contains_key(string(key))))
            && obj.iter().all(|(k, v)| match string(&fields[k]["type"]) {
                "string" => v.is_string(),
                "integer" => v.is_i64(),
                "number" => v.is_number(),
                "object" => v.is_object(),
                _ => false,
            })
    }) {
        return Some(Err("任务参数无效".into()));
    }
    if matches!(
        name,
        "start_goal"
            | "control_goal"
            | "delegate_background"
            | "schedule_task"
            | "investigate_issue"
    ) && let Err(e) = require_input(db, id)
    {
        return Some(Err(e.1.to_owned()));
    }
    if matches!(
        name,
        "investigate_issue" | "investigation_status" | "merge_investigation"
    ) {
        return Some(investigate::tool(db, name, args, id).map_err(|e| e.1.to_owned()));
    }
    let mut body = args.clone();
    let route = match name {
        "remind_me" if args.is_object() => {
            body["minutesFromNow"] = args["minutes"].clone();
            vec!["reminders"]
        }
        "schedule_task" => vec!["schedules"],
        "delegate_background" => vec!["background"],
        "start_goal" => vec!["goals"],
        "list_goals" => vec![],
        "control_goal" if matches!(string(&args["action"]), "resume" | "accept" | "cancel") => {
            vec!["goals", string(&args["id"]), string(&args["action"])]
        }
        "control_goal" | "remind_me" => return Some(Err("任务参数无效".into())),
        _ => return None,
    };
    let result = (|| -> Api<Value> {
        owner(db, id, true)?;
        if route.is_empty() {
            return Ok(views::goals(db)?);
        }
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let cid = if route.len() == 3 {
            tx.query_row(
                "SELECT owner FROM task_items WHERE kind='goals' AND id=?",
                [route[1]],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(MISSING)?
        } else {
            id
        };
        owner(&tx, cid, true)?;
        let item = write(&tx, cid, &route, &body)?;
        tx.commit()?;
        Ok(item)
    })();
    Some(result.map_err(|e| e.1.to_owned()))
}

fn require_input(db: &Connection, id: i64) -> Api<()> {
    // A placed turn is unique per conversation. Never infer authority from the newest queued input.
    const DENIED: Fault = Fault(403, "需要用户本人当前的直接指示");
    // Standalone task stores have no chat inputs. The chat schema installs both tables together.
    if !db.table_exists(None, "entries")? && !db.table_exists(None, "submissions")? {
        return Ok(());
    }
    let text:String=db.query_row("SELECT e.text FROM submissions s JOIN entries e ON s.id=e.id AND s.conversation_id=e.conversation_id
        WHERE s.conversation_id=? AND s.state='placed' AND e.kind='user'
        AND json_type(e.extra,'$.peer') IS NULL AND json_type(e.extra,'$.origin') IS NULL",
        [id],|r|r.get(0)).optional()?.ok_or(DENIED)?;
    let text = text.trim();
    if text.is_empty()
        || text.starts_with("[定时提醒]")
        || text.starts_with("<引用>")
        || text
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("[Teams"))
    {
        return Err(DENIED);
    }
    Ok(())
}
