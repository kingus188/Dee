//! State projection for durable runs. No task is resumed or retried on read.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Execution {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Background { job_cancelled: bool },
    Schedule,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delegation {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Runtime {
    NoTaskId,
    Unconfirmed,
    Terminal,
    Aborted,
}

impl Runtime {
    fn terminal(self) -> bool {
        matches!(self, Self::Terminal | Self::Aborted)
    }

    fn cancellation(self) -> Cancellation {
        match self {
            Self::NoTaskId => Cancellation::Unknown,
            Self::Unconfirmed => Cancellation::Requested,
            Self::Terminal | Self::Aborted => Cancellation::Confirmed,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Waiting,
    Review,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cancellation {
    NotRequested,
    Requested,
    Confirmed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Goal {
    Running,
    WaitingTime,
    WaitingUser,
    Blocked,
    Review,
    Completed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoundOutcome {
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Review {
    NotApplicable,
    Pending,
    Accepted,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    NotApplicable,
    Pending,
    Delivered,
    Failed,
    Unknown,
}

impl Delivery {
    pub fn daylight(linked: bool, status: Option<Self>, error: Option<&str>) -> Self {
        if !linked {
            Self::NotApplicable
        } else if error.is_some_and(|message| !message.is_empty()) {
            Self::Failed
        } else {
            status.unwrap_or(Self::Unknown)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Run {
    pub status: Status,
    pub cancellation: Cancellation,
    pub review: Review,
}

impl Run {
    fn new(status: Status, cancellation: Cancellation, result: Option<&str>) -> Self {
        let review = if matches!(status, Status::Succeeded | Status::Review)
            && result.is_some_and(|text| !text.is_empty())
        {
            Review::Pending
        } else {
            Review::NotApplicable
        };
        Self {
            status,
            cancellation,
            review,
        }
    }

    pub fn execution(
        source: Source,
        state: Execution,
        runtime: Runtime,
        result: Option<&str>,
    ) -> Self {
        let cancelled = state == Execution::Cancelled
            || matches!(
                source,
                Source::Background {
                    job_cancelled: true
                }
            );
        let status = match state {
            Execution::Queued | Execution::Running if cancelled => Status::Cancelled,
            Execution::Queued | Execution::Running if runtime.terminal() => Status::Interrupted,
            Execution::Queued => Status::Queued,
            Execution::Running => Status::Running,
            Execution::Done => Status::Succeeded,
            Execution::Failed => Status::Failed,
            Execution::Cancelled => Status::Cancelled,
        };
        let cancellation = match source {
            _ if !cancelled => Cancellation::NotRequested,
            // A terminated schedule watcher cannot attest to the model stopping.
            Source::Schedule if runtime.terminal() => Cancellation::Unknown,
            Source::Schedule => Cancellation::Requested,
            Source::Background { .. } => runtime.cancellation(),
        };
        Self::new(status, cancellation, result)
    }

    pub fn delegation(state: Delegation, runtime: Runtime, result: Option<&str>) -> Self {
        let status = match state {
            Delegation::Running if runtime.terminal() => Status::Interrupted,
            Delegation::Running => Status::Running,
            Delegation::Done => Status::Succeeded,
            Delegation::Failed => Status::Failed,
        };
        let cancellation = if runtime == Runtime::Aborted {
            Cancellation::Confirmed
        } else {
            Cancellation::NotRequested
        };
        Self::new(status, cancellation, result)
    }

    pub fn goal(goal: Goal, round: u32, runtime: Runtime, summary: &str) -> Self {
        let status = match goal {
            Goal::Running if runtime.terminal() => Status::Interrupted,
            Goal::Running if round == 0 => Status::Queued,
            Goal::Running => Status::Running,
            Goal::WaitingTime | Goal::WaitingUser => Status::Waiting,
            Goal::Blocked => Status::Failed,
            Goal::Review => Status::Review,
            Goal::Completed => Status::Succeeded,
            Goal::Cancelled => Status::Cancelled,
        };
        let cancellation = if goal == Goal::Cancelled {
            runtime.cancellation()
        } else {
            Cancellation::NotRequested
        };
        Self::new(status, cancellation, Some(summary))
    }

    pub fn history(
        goal: Goal,
        current: bool,
        complete: bool,
        outcome: RoundOutcome,
        runtime: Runtime,
    ) -> Self {
        let status = match outcome {
            RoundOutcome::Succeeded if complete => Status::Review,
            RoundOutcome::Succeeded => Status::Succeeded,
            RoundOutcome::Failed => Status::Failed,
            RoundOutcome::Cancelled => Status::Cancelled,
            RoundOutcome::Interrupted => Status::Interrupted,
        };
        let cancellation = match outcome {
            RoundOutcome::Cancelled if current => runtime.cancellation(),
            RoundOutcome::Cancelled | RoundOutcome::Interrupted => Cancellation::Unknown,
            _ => Cancellation::NotRequested,
        };
        let review = if !complete {
            Review::NotApplicable
        } else if current && goal == Goal::Completed {
            Review::Accepted
        } else {
            Review::Pending
        };
        Self {
            status,
            cancellation,
            review,
        }
    }

    pub fn attention(self, delivery: Delivery) -> Vec<&'static str> {
        let mut reasons = Vec::new();
        match self.status {
            Status::Failed => reasons.push("Failed"),
            Status::Interrupted => reasons.push("Interrupted"),
            _ => {}
        }
        if self.review == Review::Pending {
            reasons.push("Review pending");
        }
        match delivery {
            Delivery::Unknown => reasons.push("Delivery unknown"),
            Delivery::Failed => reasons.push("Delivery failed"),
            _ => {}
        }
        if matches!(
            self.cancellation,
            Cancellation::Requested | Cancellation::Unknown
        ) {
            reasons.push("Stop pending");
        }
        if self.status == Status::Waiting {
            reasons.push("Waiting");
        }
        reasons
    }
}
