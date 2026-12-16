//! Coordinate one Process Priority and Efficiency Mode pass.
//! Selection precedes withdrawal. The shared controller retains both properties and the journal.
pub(crate) mod efficiency_mode;
#[cfg(test)]
mod native_tests;
pub(crate) mod process_priority;

use crate::{control::process::ProcessControlError, rules::ExecutionFailureTracker};

fn record_target_failure(
    tracker: &mut ExecutionFailureTracker,
    path: &str,
    error: &ProcessControlError,
) {
    // Neither property was attempted if identity verification failed. Preserve the
    // existing history and allow either feature to retry on the next eligible pass.
    if !matches!(error, ProcessControlError::IdentityUnavailable(_)) {
        crate::features::record_process_mutation_failure(tracker, path, error);
    }
}

#[test]
fn verification_failures_neither_add_nor_clear_target_history() {
    let mut tracker = ExecutionFailureTracker::default();
    let path = r"C:\Apps\app.exe";
    let uncertain = ProcessControlError::IdentityUnavailable("unverified".into());
    record_target_failure(&mut tracker, path, &uncertain);
    record_target_failure(
        &mut tracker,
        path,
        &ProcessControlError::Recovery("blocked".into()),
    );
    assert!(tracker.is_empty());
    record_target_failure(
        &mut tracker,
        path,
        &ProcessControlError::Failed("apply".into()),
    );
    record_target_failure(&mut tracker, path, &uncertain);
    assert!(tracker.has_key_failure(path));
}
