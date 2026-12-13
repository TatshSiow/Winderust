use crate::{control::process::ProcessControlError, rules::ExecutionFailureTracker};

pub(crate) mod advanced_controls;
pub(crate) mod cpu_control;
pub(crate) mod power_plan_control;
pub(crate) mod priority_control;
pub(crate) mod watchdog;

fn record_process_mutation_failure(
    tracker: &mut ExecutionFailureTracker,
    executable_path: &str,
    error: &ProcessControlError,
) {
    if !matches!(error, ProcessControlError::Recovery(_)) {
        tracker.record_process_failure(executable_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        action_log::MUTATION_RECOVERY_BLOCKED,
        rules::execution_failure::MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
    };

    #[test]
    fn session_recovery_failure_cannot_auto_exclude_a_process() {
        let mut tracker = ExecutionFailureTracker::default();
        let path = r"C:\Apps\app.exe";
        let blocked = ProcessControlError::Recovery(MUTATION_RECOVERY_BLOCKED.to_owned());
        let uncertain =
            ProcessControlError::Recovery("Could not verify the original priority.".to_owned());
        let attempts = MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD;

        record_process_mutation_failure(&mut tracker, path, &uncertain);
        for _ in 0..attempts {
            record_process_mutation_failure(&mut tracker, path, &blocked);
        }
        assert!(tracker.is_empty());

        for application_failure in [
            ProcessControlError::Failed(MUTATION_RECOVERY_BLOCKED.to_owned()),
            ProcessControlError::AccessDenied("Access is denied.".to_owned()),
        ] {
            tracker.clear();
            for _ in 0..attempts {
                record_process_mutation_failure(&mut tracker, path, &application_failure);
            }
            assert!(tracker.process_suppression(path).newly_suppressed);
        }
    }
}
