use crate::schema::Nullable;
use serde_json::Number;

contracts! {
    enum RunResultDeliveryStatus {
        Pending = "pending",
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        Unknown = "unknown",
    }

    enum RunResultDeliveryPhase { Deliver = "deliver", Notify = "notify" }

    enum RunResultDeliveryNotification {
        Queued = "queued",
        Skipped = "skipped",
        Unknown = "unknown",
    }

    /// Schedule result processing, separate from Daylight synchronization and external receipts.
    pub struct RunResultDelivery {
        status: RunResultDeliveryStatus,
        phase?: RunResultDeliveryPhase,
        attempts?: Number,
        rebuilds?: Number,
        error?: String,
        /// queued means durable notification admission, never recipient delivery.
        notification?: RunResultDeliveryNotification,
    }

    enum UnifiedRunSource {
        Delegate = "delegate",
        Background = "background",
        Schedule = "schedule",
        Goal = "goal",
    }

    enum UnifiedRunStatus {
        Queued = "queued",
        Running = "running",
        Succeeded = "succeeded",
        Failed = "failed",
        Cancelled = "cancelled",
        Waiting = "waiting",
        Review = "review",
        Interrupted = "interrupted",
    }

    enum UnifiedRunCancellation {
        NotRequested = "not_requested",
        Requested = "requested",
        Confirmed = "confirmed",
        Unknown = "unknown",
    }

    enum UnifiedRunDeliveryStatus {
        NotApplicable = "not_applicable",
        Pending = "pending",
        Delivered = "delivered",
        Failed = "failed",
        Unknown = "unknown",
    }

    struct UnifiedRunDelivery {
        status: UnifiedRunDeliveryStatus,
        detail?: String,
    }

    enum UnifiedRunReviewStatus {
        Pending = "pending",
        Accepted = "accepted",
        Rejected = "rejected",
        NotApplicable = "not_applicable",
    }

    struct UnifiedRunReview {
        status: UnifiedRunReviewStatus,
        note?: String,
        reviewed_at?: Number,
    }

    /// A task can produce several runs; neither a completed run nor a model report is human acceptance.
    pub struct UnifiedRun {
        id: String,
        task_id: String,
        conversation_id: Number,
        worker_conversation_id?: Number,
        source: UnifiedRunSource,
        status: UnifiedRunStatus,
        text: String,
        started_at: Nullable<Number>,
        finished_at: Nullable<Number>,
        result: Nullable<String>,
        error: Nullable<String>,
        evidence: Vec<String>,
        cancellation: UnifiedRunCancellation,
        delivery: UnifiedRunDelivery,
        result_delivery?: RunResultDelivery,
        review: UnifiedRunReview,
        /// Opaque fingerprint of the execution result, independent of a review.
        revision: String,
    }

    enum RunReviewRequestDecision { Accepted = "accepted", Rejected = "rejected" }

    pub struct RunReviewRequest {
        run_id: String,
        revision: String,
        decision: RunReviewRequestDecision,
        note?: String,
    }
}
