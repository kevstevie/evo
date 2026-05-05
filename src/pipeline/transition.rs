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
}
