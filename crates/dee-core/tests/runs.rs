use dee_core::runs::*;

#[test]
fn review_and_delivery_are_independent() {
    let run = Run::execution(
        Source::Schedule,
        Execution::Done,
        Runtime::Terminal,
        Some("报告"),
    );
    assert_eq!(run.status, Status::Succeeded);
    assert_eq!(run.review, Review::Pending);
    assert_eq!(
        run.attention(Delivery::daylight(true, None, None)),
        ["Review pending", "Delivery unknown"]
    );
    assert_eq!(run.attention(Delivery::Delivered), ["Review pending"]);
    assert_eq!(
        Delivery::daylight(true, Some(Delivery::Delivered), Some("error")),
        Delivery::Failed
    );
    assert_eq!(
        Delivery::daylight(false, None, Some("error")),
        Delivery::NotApplicable
    );
    assert_eq!(
        Run::execution(
            Source::Schedule,
            Execution::Done,
            Runtime::Terminal,
            Some("")
        )
        .review,
        Review::NotApplicable
    );
}

#[test]
fn stopping_a_watcher_does_not_confirm_cancellation() {
    let run = Run::execution(
        Source::Schedule,
        Execution::Cancelled,
        Runtime::Terminal,
        None,
    );
    assert_eq!(run.cancellation, Cancellation::Unknown);
    assert_eq!(run.attention(Delivery::NotApplicable), ["Stop pending"]);
    let job = Source::Background {
        job_cancelled: true,
    };
    let pending = Run::execution(job, Execution::Running, Runtime::Unconfirmed, None);
    assert_eq!(pending.status, Status::Cancelled);
    assert_eq!(pending.cancellation, Cancellation::Requested);
    assert_eq!(
        Run::execution(job, Execution::Running, Runtime::Terminal, None).cancellation,
        Cancellation::Confirmed
    );
}

#[test]
fn interruption_is_preserved_for_aborted_delegation() {
    let run = Run::delegation(Delegation::Running, Runtime::Aborted, None);
    assert_eq!(run.status, Status::Interrupted);
    assert_eq!(run.cancellation, Cancellation::Confirmed);
    assert_eq!(run.attention(Delivery::NotApplicable), ["Interrupted"]);
}

#[test]
fn only_the_current_completed_round_is_accepted() {
    for current in [true, false] {
        let run = Run::history(
            Goal::Completed,
            current,
            true,
            RoundOutcome::Succeeded,
            Runtime::Terminal,
        );
        assert_eq!(
            run.review,
            if current {
                Review::Accepted
            } else {
                Review::Pending
            }
        );
    }
    let old = Run::history(
        Goal::Running,
        false,
        false,
        RoundOutcome::Cancelled,
        Runtime::Terminal,
    );
    assert_eq!(old.cancellation, Cancellation::Unknown);
    assert_eq!(
        Run::goal(Goal::Running, 0, Runtime::Unconfirmed, "").status,
        Status::Queued
    );
    assert_eq!(
        Run::goal(Goal::Running, 1, Runtime::Terminal, "").status,
        Status::Interrupted
    );
}
