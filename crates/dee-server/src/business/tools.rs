use super::*;
use daylight::{COLORS, PRIORITIES, STATUSES};

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn spec(name: &str, description: &str, fields: Value, required: &[&str]) -> Value {
    json!({"name":name,"description":description,"parameters":object(fields,required)})
}

pub(super) fn definitions() -> Vec<Value> {
    let id = json!({"type":"string","format":"uuid"});
    let color = json!({"type":"string","enum":COLORS});
    let status = json!({"type":"string","enum":STATUSES});
    let item_id = json!({"type":"string","minLength":1,"maxLength":80});
    let title = json!({"type":"string","minLength":1,"maxLength":160});
    let boolean = json!({"type":"boolean"});
    let item = object(
        json!({"id":item_id,"title":title,"done":boolean}),
        &["id", "title", "done"],
    );
    let task = json!({
        "title":title, "projectId":id, "color":color, "status":status,
        "priority":{"type":"string","enum":PRIORITIES},
        "description":{"type":"string","description":"Markdown，最多 8 MiB"},
        "dueDate":{"type":["string","null"],"description":"YYYY-MM-DD 或 null"},
        "tags":{"type":"array","maxItems":8,"items":{"type":"string","minLength":1,"maxLength":24}},
        "checklist":{"type":"array","maxItems":50,"items":item}
    });
    let project = json!({"name":{"type":"string","minLength":1,"maxLength":60},
        "color":color,"description":{"type":"string","maxLength":240}});
    let changes = |fields: &Value| {
        let mut schema = object(fields.clone(), &[]);
        schema["minProperties"] = json!(1);
        json!({"id":id,"changes":schema})
    };
    let date = json!({"type":"string","description":"YYYY-MM-DD"});
    let markdown = json!({"type":"string","maxLength":16000});
    let base = object(
        json!({"revision":{"type":"integer","minimum":0}}),
        &["revision"],
    );
    vec![
        spec(
            "list_projects",
            "列出全局 Daylight 项目及 ID。",
            json!({}),
            &[],
        ),
        spec(
            "list_tasks",
            "按项目、状态或标题、备注、标签关键词搜索任务摘要，默认每页 50 条。",
            json!({"projectId":id,"status":status,"query":{"type":"string","maxLength":160},
                "limit":{"type":"integer","minimum":1,"maximum":100},
                "offset":{"type":"integer","minimum":0,"maximum":4294967295u64}}),
            &[],
        ),
        spec(
            "get_task",
            "读取任务详情、备注及子任务。",
            json!({"id":id}),
            &["id"],
        ),
        spec(
            "create_task",
            "按用户要求在已有项目创建任务，默认状态 todo、优先级 medium。",
            task.clone(),
            &["projectId", "title"],
        ),
        spec(
            "update_task",
            "只更新指定字段，数组会完整替换。",
            changes(&task),
            &["id", "changes"],
        ),
        spec(
            "mark_task",
            "变更任务状态，保留子任务状态。",
            json!({"id":id,"status":status}),
            &["id", "status"],
        ),
        spec(
            "mark_checklist_item",
            "仅修改指定子任务完成状态。",
            json!({"id":id,"itemId":item_id,"done":boolean}),
            &["id", "itemId", "done"],
        ),
        spec(
            "delete_task",
            "仅在用户明确要求删除指定任务时使用。",
            json!({"id":id}),
            &["id"],
        ),
        spec(
            "create_project",
            "创建全局 Daylight 项目。",
            project.clone(),
            &["name"],
        ),
        spec(
            "update_project",
            "只修改指定的项目字段。",
            changes(&project),
            &["id", "changes"],
        ),
        spec(
            "delete_project",
            "仅在用户明确要求删除项目及其所有任务时使用。",
            json!({"id":id}),
            &["id"],
        ),
        spec(
            "todo",
            "add 加到收件箱，done 完成首个匹配的未完成任务。",
            json!({"action":{"type":"string","enum":["add","done"]},"text":{"type":"string","minLength":1}}),
            &["action", "text"],
        ),
        spec(
            "list_daily_reports",
            "按日期倒序列出日报日期及版本。",
            json!({}),
            &[],
        ),
        spec(
            "get_daily_report",
            "读取指定日期的日报及版本，尚未记录时返回 null。",
            json!({"date":date}),
            &["date"],
        ),
        spec(
            "save_daily_report",
            "用户要求保存日报时，先读取合并，使用原版本，新建传 null。仅拟稿时不调用。",
            json!({"date":date,"markdown":markdown,"revision":{"type":["integer","null"],"minimum":1}}),
            &["date", "markdown", "revision"],
        ),
        spec("get_notes", "读取跨会话个人笔记及版本。", json!({}), &[]),
        spec(
            "edit_note",
            "按用户要求保存个人笔记。先读取，base 只传 revision。index 从 0 开始，新建传 null。",
            json!({"base":base,"index":{"type":["integer","null"],"minimum":0},"text":markdown}),
            &["base", "index", "text"],
        ),
    ]
}

// Codex returns untrusted JSON. Enforce the subset used above before merging any patches.
pub(super) fn matches_schema(schema: &Value, value: &Value) -> bool {
    let kind = &schema["type"];
    if value.is_null() {
        return kind
            .as_array()
            .is_some_and(|types| types.iter().any(|t| t == "null"));
    }
    let kind = kind.as_str().or_else(|| kind[0].as_str());
    match kind {
        Some("object") => value.as_object().is_some_and(|obj| {
            let fields = &schema["properties"];
            (schema["minProperties"] != 1 || !obj.is_empty())
                && schema["required"].as_array().is_some_and(|names| {
                    names
                        .iter()
                        .all(|n| n.as_str().is_some_and(|k| obj.contains_key(k)))
                })
                && obj
                    .iter()
                    .all(|(k, v)| fields.get(k).is_some_and(|s| matches_schema(s, v)))
        }),
        Some("array") => value.as_array().is_some_and(|items| {
            schema["maxItems"]
                .as_u64()
                .is_none_or(|max| items.len() as u64 <= max)
                && items.iter().all(|v| matches_schema(&schema["items"], v))
        }),
        Some("boolean") => value.is_boolean(),
        Some("integer") => integer(value).is_some_and(|n| {
            schema["minimum"].as_i64().is_none_or(|min| n >= min)
                && schema["maximum"].as_i64().is_none_or(|max| n <= max)
        }),
        Some("string") => value.as_str().is_some_and(|s| {
            (schema["format"] != "uuid" || (s.len() == 36 && uuid::Uuid::parse_str(s).is_ok()))
                && (schema["minLength"] != 1 || !s.trim().is_empty())
                && schema["maxLength"]
                    .as_u64()
                    .is_none_or(|max| s.chars().count() as u64 <= max)
                && schema["enum"]
                    .as_array()
                    .is_none_or(|items| items.contains(value))
        }),
        _ => false,
    }
}
