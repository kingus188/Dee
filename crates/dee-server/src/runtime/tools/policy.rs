use crate::{personal, state::App, tasks};
use serde_json::{Value, json};

pub(crate) fn available(app: &App, interactive: bool, goal: bool) -> Vec<Value> {
    let mut tools = app
        .business
        .as_ref()
        .map_or_else(Vec::new, crate::business::Business::tools);
    tools.extend(personal::tools());
    tools.extend(tasks::tools());
    tools.extend(super::utility::tools());
    if interactive {
        tools.push(json!({"name":"delegate","description":"独立完成一项只读子任务并等待结果。仅提供必要信息，不传凭据。","parameters":{"type":"object","additionalProperties":false,"properties":{"task":{"type":"string","minLength":1,"maxLength":8000}},"required":["task"]}}));
        tools.extend(crate::channels::teams::actions::tools());
    }
    if interactive || goal {
        tools.extend(crate::history::tools());
        tools.extend(crate::materials::tools());
        tools.extend(crate::channels::mail::tools());
        tools.extend(crate::channels::teams::tools::tools());
    }
    if interactive && app.auth.can_delegate() {
        tools.extend(crate::peers::tools());
    }
    if goal {
        tasks::goal_tools(&mut tools);
    } else if !interactive {
        tools.retain(|t| {
            matches!(
                t["name"].as_str(),
                Some(
                    "get_daily_report"
                        | "current_time"
                        | "fetch_page"
                        | "list_daily_reports"
                        | "search_knowledge"
                        | "read_knowledge"
                        | "list_tasks"
                )
            )
        });
    }
    tools
}
