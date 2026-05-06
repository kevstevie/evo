use crate::config::FailurePolicy;

/// What the orchestrator should do after a stage's gate fails.
/// (Only failure paths — success always means "advance".)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureAction {
    /// Attempts remain; retry the same stage.
    Retry,
    /// Attempts exhausted; roll back to the previous stage.
    Rollback,
    /// Attempts exhausted; abort the run.
    Abort,
    /// Attempts exhausted; write escalation marker and exit.
    Escalate,
}

pub fn decide_after_failure(
    attempts: u32,
    max_retries: u32,
    policy: FailurePolicy,
) -> FailureAction {
    if attempts < max_retries {
        return FailureAction::Retry;
    }
    match policy {
        FailurePolicy::Retry => FailureAction::Abort,
        FailurePolicy::RetryThenRollback => FailureAction::Rollback,
        FailurePolicy::RetryThenEscalate => FailureAction::Escalate,
    }
}

/// What the orchestrator should do after a stage's gate passes when the stage
/// has a `loop_back` partner. Pure decision logic — index lookup and state
/// mutation happen in the orchestrator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopAction {
    /// Either no loop_back, or this gate pass completes the final iteration.
    Advance,
    /// Jump back to the partner stage; another (partner, self) iteration follows.
    LoopBack,
}

/// `prior_iteration` is the count of completions *before* the current gate
/// pass; the upcoming iteration is `prior_iteration + 1`. The loop terminates
/// once that value reaches `max_iterations`.
pub fn decide_after_pass(prior_iteration: u32, max_iterations: u32) -> LoopAction {
    if prior_iteration + 1 >= max_iterations {
        LoopAction::Advance
    } else {
        LoopAction::LoopBack
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_when_attempts_remain() {
        assert_eq!(
            decide_after_failure(1, 3, FailurePolicy::RetryThenRollback),
            FailureAction::Retry
        );
    }

    #[test]
    fn rollback_after_exhaustion_with_rollback_policy() {
        assert_eq!(
            decide_after_failure(3, 3, FailurePolicy::RetryThenRollback),
            FailureAction::Rollback
        );
    }

    #[test]
    fn abort_after_exhaustion_with_retry_only() {
        assert_eq!(
            decide_after_failure(3, 3, FailurePolicy::Retry),
            FailureAction::Abort
        );
    }

    #[test]
    fn escalate_after_exhaustion_with_escalate_policy() {
        assert_eq!(
            decide_after_failure(5, 5, FailurePolicy::RetryThenEscalate),
            FailureAction::Escalate
        );
    }

    #[test]
    fn loop_back_until_max_iterations_reached() {
        // max=3 → 1st (prior=0) and 2nd (prior=1) pass loop back; 3rd (prior=2) advances.
        assert_eq!(decide_after_pass(0, 3), LoopAction::LoopBack);
        assert_eq!(decide_after_pass(1, 3), LoopAction::LoopBack);
        assert_eq!(decide_after_pass(2, 3), LoopAction::Advance);
    }

    #[test]
    fn max_iterations_one_advances_immediately() {
        // max=1 means "run once with no loop"; the only pass advances.
        assert_eq!(decide_after_pass(0, 1), LoopAction::Advance);
    }

    #[test]
    fn iteration_already_at_max_advances() {
        // Defensive: if the counter was somehow above max, still advance
        // rather than loop forever.
        assert_eq!(decide_after_pass(5, 3), LoopAction::Advance);
    }
}
