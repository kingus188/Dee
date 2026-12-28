use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    pub enum NotificationPriority { Normal = "normal", Urgent = "urgent", Approval = "approval" }

    pub enum NotificationStatus {
        Pending = "pending",
        Sent = "sent",
        Failed = "failed",
        Cancelled = "cancelled",
    }

    pub struct NotificationReadState {
        keys: Vec<String>,
    }

    pub struct NotificationReadPatch {
        keys: Vec<String>,
        read: bool,
    }

    pub struct NotificationQuietHours {
        enabled: bool,
        start: String,
        end: String,
        time_zone: String,
    }

    pub struct WebhookDigestPreferences {
        enabled: bool,
        window_seconds: Number,
    }

    pub struct WebhookAttentionPreferences {
        enabled: bool,
        max_per_hour: Number,
        cooldown_seconds: Number,
    }

    /// Requested reminders and schedules retain their existing delivery timing.
    pub enum NotificationAttentionClass {
        Normal = "normal",
        Requested = "requested",
        Unclassified = "unclassified",
    }

    pub enum NotificationDeliveryReason {
        Ready = "ready",
        QuietHours = "quiet_hours",
        Cooldown = "cooldown",
        HourlyBudget = "hourly_budget",
        RetryBackoff = "retry_backoff",
        DigestWindow = "digest_window",
    }

    pub struct NotificationPreferences {
        quiet_hours: NotificationQuietHours,
        webhook_digest?: WebhookDigestPreferences,
        webhook_attention?: WebhookAttentionPreferences,
    }

    struct NotificationRecordDelivery {
        priority: NotificationPriority,
        category: NotificationAttentionClass,
        reason: NotificationDeliveryReason,
    }

    pub struct NotificationRecord {
        id: String,
        /// Present for persisted digest delivery units; source records remain stored.
        member_ids?: Vec<String>,
        status: NotificationStatus,
        attempts: Number,
        next_at: Number,
        created_at: Number,
        finished_at: Nullable<Number>,
        last_error: Nullable<String>,
        /// Structured policy explanation only; never contains message content or destination.
        delivery?: NotificationRecordDelivery,
    }

    pub struct NotificationOverview {
        enabled: bool,
        mode: String,
        kind: String,
        items: Vec<NotificationRecord>,
    }
}
