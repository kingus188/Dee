use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    @mail::{MailMessage};
    @tasks::{ExecutionRun};

    enum WorkspaceActivityKind {
        Reminder = "reminder",
        Schedule = "schedule",
        Background = "background",
    }

    pub struct WorkspaceActivity {
        id: String,
        kind: WorkspaceActivityKind,
        /// Owning parent conversation, not the background worker's child conversation.
        conversation_id: Number,
        conversation_title: String,
        text: String,
        status: String,
        at: Nullable<Number>,
        /// Reminders have no creation timestamp; they use the owning conversation's createdAt.
        created_at: Number,
        result?: Nullable<String>,
        daylight_task_id?: String,
        execution?: ExecutionRun,
    }

    pub struct WorkspaceActivities {
        items: Vec<WorkspaceActivity>,
        total: Number,
        truncated: bool,
    }

    struct MailOverview {
        enabled: bool,
        connected: bool,
        offline: bool,
        last_success_at: Nullable<String>,
        error: String,
        syncing: bool,
    }

    pub struct WorkspaceMail {
        status: MailOverview,
        messages: Vec<MailMessage>,
    }

    enum AttentionReason {
        Waiting = "Waiting",
        ArchivePending = "Archive pending",
        Failed = "Failed",
        Interrupted = "Interrupted",
        ReviewPending = "Review pending",
        DeliveryUnknown = "Delivery unknown",
        DeliveryFailed = "Delivery failed",
        StopPending = "Stop pending",
    }

    enum AttentionItemTarget { Conversation = "conversation", Tasks = "tasks" }

    pub struct AttentionItem {
        id: String,
        conversation_id: Number,
        conversation_title: String,
        text: String,
        reasons: Vec<AttentionReason>,
        target: AttentionItemTarget,
        run_id?: String,
        at: Nullable<Number>,
    }

    pub struct WorkspaceAttention {
        items: Vec<AttentionItem>,
        total: Number,
        truncated: bool,
    }
}
