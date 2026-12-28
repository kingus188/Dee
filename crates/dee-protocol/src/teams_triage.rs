use crate::schema::{Flag, Nullable};
use serde_json::Number;

contracts! {
    /// Background collection is independent from notification delivery and task creation.
    pub struct TeamsSyncSettings {
        enabled: bool,
        time_zone: String,
        work_days: Vec<Number>,
        work_start: String,
        work_end: String,
        work_interval_minutes: Number,
        off_hours_interval_minutes: Number,
        archive_interval_minutes: Number,
        normal_digest_minutes: Number,
    }

    enum TeamsTriageItemAttention { Now = "now", Later = "later", Unclear = "unclear" }

    pub struct TeamsTriageItem {
        id: String,
        revision: Number,
        chat_id: String,
        chat_label: String,
        sender_name: String,
        created_at: String,
        text: String,
        source_url?: String,
        attention: TeamsTriageItemAttention,
        reason: String,
        uncertainty: String,
        suggest_todo: bool,
        suggested_title: String,
    }

    pub struct TeamsTriageOverview {
        enabled: bool,
        last_success_at: Nullable<String>,
        stale: bool,
        settings: TeamsSyncSettings,
        items: Vec<TeamsTriageItem>,
        truncated: bool,
    }

    enum TriageActionKind { Create = "create", Dismiss = "dismiss", Snooze = "snooze" }

    pub struct TeamsTriageAction {
        id: String,
        revision: Number,
        action: TriageActionKind,
    }

    pub struct TeamsTriageActionResult {
        ok: Flag<true>,
        task_id?: String,
    }
}
