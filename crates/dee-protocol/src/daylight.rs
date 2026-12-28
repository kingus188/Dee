use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    pub enum DaylightStatus { Todo = "todo", Doing = "doing", Review = "review", Done = "done" }

    pub enum DaylightColor {
        Peach = "peach",
        Lavender = "lavender",
        Mint = "mint",
        Sky = "sky",
        Rose = "rose",
    }

    pub enum DaylightPriority { Low = "low", Medium = "medium", High = "high" }

    pub interface DaylightProject {
        id: String,
        name: String,
        description: String,
        color: DaylightColor,
    }

    pub interface DaylightChecklistItem {
        id: String,
        title: String,
        done: bool,
    }

    pub interface DaylightTask {
        id: String,
        project_id: String,
        title: String,
        description: String,
        status: DaylightStatus,
        priority: DaylightPriority,
        color: DaylightColor,
        due_date: Nullable<String>,
        tags: Vec<String>,
        checklist: Vec<DaylightChecklistItem>,
        created_at: Number,
        position: Number,
    }

    pub interface DaylightSnapshot {
        projects: Vec<DaylightProject>,
        tasks: Vec<DaylightTask>,
    }

    pub struct DaylightTaskPatch {
        project_id?: String,
        title?: String,
        description?: String,
        status?: DaylightStatus,
        priority?: DaylightPriority,
        color?: DaylightColor,
        due_date?: Nullable<String>,
        tags?: Vec<String>,
        checklist?: Vec<DaylightChecklistItem>,
        position?: Number,
    }

    pub struct LegacyTodo {
        text: String,
        done: bool,
    }

    pub struct DaylightImportResult {
        projects: Number,
        tasks: Number,
    }
}
