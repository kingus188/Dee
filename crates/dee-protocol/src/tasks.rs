use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    @runs::{UnifiedRun};
    @goals::{Goal};

    enum DailyRuleKind { Daily = "daily" }

    struct DailyRule {
        kind: DailyRuleKind,
        time: String,
        time_zone: String,
    }

    enum WeeklyRuleKind { Weekly = "weekly" }

    struct WeeklyRule {
        kind: WeeklyRuleKind,
        time: String,
        time_zone: String,
        weekdays: Vec<Number>,
    }

    enum MonthlyRuleKind { Monthly = "monthly" }

    struct MonthlyRule {
        kind: MonthlyRuleKind,
        time: String,
        time_zone: String,
        month_day: Number,
    }

    pub union CalendarRule { Daily(DailyRule), Weekly(WeeklyRule), Monthly(MonthlyRule) }

    enum ExecutionRunKind { Schedule = "schedule", Background = "background" }

    enum ExecutionRunStatus {
        Queued = "queued",
        Running = "running",
        Done = "done",
        Failed = "failed",
        Cancelled = "cancelled",
    }

    enum ExecutionRunDeliveryStatus {
        Pending = "pending",
        Delivered = "delivered",
        Failed = "failed",
        Unknown = "unknown",
        NotApplicable = "not_applicable",
    }

    pub struct ExecutionRun {
        id: String,
        kind: ExecutionRunKind,
        task_id: String,
        conversation_id: Number,
        text: String,
        status: ExecutionRunStatus,
        queued_at: Number,
        started_at: Nullable<Number>,
        finished_at: Nullable<Number>,
        result: Nullable<String>,
        error: Nullable<String>,
        submission_id?: Number,
        answer_id?: Number,
        runtime_task_id?: Number,
        daylight_task_id?: String,
        worker_conversation_id?: Number,
        delivery_error?: String,
        delivery_status?: ExecutionRunDeliveryStatus,
    }

    enum ScheduleStatus {
        Active = "active",
        Paused = "paused",
        Cancelled = "cancelled",
        Completed = "completed",
        Failed = "failed",
    }

    pub struct Schedule {
        id: String,
        text: String,
        next_at: Nullable<Number>,
        every_minutes: Number,
        runs: Number,
        last_run_at: Nullable<Number>,
        status: ScheduleStatus,
        revision: Number,
        created_at: Number,
        job_id?: Number,
        calendar?: CalendarRule,
        daylight_task_id?: String,
    }

    enum BackgroundJobStatus {
        Running = "running",
        Cancelled = "cancelled",
        Failed = "failed",
        Done = "done",
    }

    pub struct BackgroundJob {
        id: String,
        text: String,
        status: BackgroundJobStatus,
        conversation_id: Nullable<Number>,
        created_at: Number,
        result: Nullable<String>,
        task_id?: Number,
        finished_at?: Number,
        daylight_task_id?: String,
    }

    enum ReminderStatus { Scheduled = "scheduled", Cancelled = "cancelled", Fired = "fired" }

    pub struct Reminder {
        id: Number,
        text: String,
        at: Number,
        status: ReminderStatus,
    }

    pub struct Management {
        runs?: Vec<UnifiedRun>,
        schedules: Vec<Schedule>,
        background: Vec<BackgroundJob>,
        reminders: Vec<Reminder>,
        executions?: Vec<ExecutionRun>,
        goals?: Vec<Goal>,
    }

    pub struct ScheduleRequest {
        text: String,
        minutes_from_now?: Number,
        every_minutes?: Number,
        calendar?: CalendarRule,
        request_id?: String,
        daylight_task_id?: String,
    }

    pub struct BackgroundRequest {
        text: String,
        request_id?: String,
        daylight_task_id?: String,
    }

    /// revision 必须匹配当前计划；编辑先暂停、停止旧 job 再替换，失败时保留暂停状态。
    pub struct ScheduleEditRequest {
        text: String,
        minutes_from_now?: Number,
        every_minutes?: Number,
        calendar?: CalendarRule,
        revision: Number,
    }

    /// 提醒正文 1～1000 字，延迟 0.25～1440 分钟；requestId 最多 100 字。
    pub struct ReminderRequest {
        text: String,
        minutes_from_now: Number,
        request_id?: String,
    }

    /// at 必须匹配原提醒；编辑先取消并停止旧任务，再创建新 id；失败时旧项保持已取消。
    pub struct ReminderEditRequest {
        text: String,
        minutes_from_now: Number,
        at: Number,
    }
}
