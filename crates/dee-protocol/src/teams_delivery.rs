use serde_json::Number;

contracts! {
    enum TeamsDeliveryIssueState { Sending = "sending", Unknown = "unknown" }

    enum TeamsDeliveryIssueSourceStatus { Current = "current", Invalidated = "invalidated" }

    enum TeamsDeliveryIssueReceipt { Unavailable = "unavailable" }

    pub struct TeamsDeliveryIssue {
        id: String,
        state: TeamsDeliveryIssueState,
        created_at: Number,
        source_count: Number,
        source_status: TeamsDeliveryIssueSourceStatus,
        receipt: TeamsDeliveryIssueReceipt,
    }

    pub struct TeamsDeliveryIssues {
        available: bool,
        items: Vec<TeamsDeliveryIssue>,
        truncated: bool,
    }

    enum TeamsDeliveryRecheckSourceCheck {
        Verified = "verified",
        Invalidated = "invalidated",
    }

    enum TeamsDeliveryRecheckDeliveryCheck { Unconfirmed = "unconfirmed" }

    pub struct TeamsDeliveryRecheck {
        item: TeamsDeliveryIssue,
        source_check: TeamsDeliveryRecheckSourceCheck,
        delivery_check: TeamsDeliveryRecheckDeliveryCheck,
    }
}
