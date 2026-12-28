use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    pub enum GoalAction {
        Continue = "continue",
        Wait = "wait",
        Ask = "ask",
        Complete = "complete",
        Blocked = "blocked",
    }

    pub enum GoalStatus {
        Running = "running",
        WaitingTime = "waiting_time",
        WaitingUser = "waiting_user",
        Blocked = "blocked",
        Review = "review",
        Completed = "completed",
        Cancelled = "cancelled",
    }

    pub struct GoalCheckpoint {
        action: GoalAction,
        summary: String,
        evidence: Vec<String>,
        next_action?: String,
        wake_at?: Number,
    }

    enum GoalRoundExecutionStatus {
        Succeeded = "succeeded",
        Failed = "failed",
        Cancelled = "cancelled",
        Interrupted = "interrupted",
    }

    struct GoalRound {
        .. checkpoint: GoalCheckpoint,
        round: Number,
        at: Number,
        started_at?: Number,
        worker_conversation_id?: Number,
        execution_status?: GoalRoundExecutionStatus,
        error?: String,
    }

    pub struct Goal {
        id: String,
        conversation_id: Number,
        text: String,
        criteria: String,
        status: GoalStatus,
        revision: Number,
        round: Number,
        used_tokens: Number,
        workers: Vec<Number>,
        max_rounds: Number,
        deadline_at: Number,
        created_at: Number,
        updated_at: Number,
        summary: String,
        wake_at: Nullable<Number>,
        updates: Vec<String>,
        history: Vec<GoalRound>,
        round_started_at?: Number,
        task_id?: Number,
        worker_conversation_id?: Number,
    }

    pub struct GoalRequest {
        text: String,
        criteria: String,
        max_rounds?: Number,
        max_minutes?: Number,
        request_id?: String,
    }

    pub struct GoalControlRequest {
        revision: Number,
        input?: String,
        request_id?: String,
    }
}
