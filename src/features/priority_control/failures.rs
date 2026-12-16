use std::{collections::BTreeSet, fmt::Display};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::normalize_path_slashes,
    rules::{
        execution_failure_suppression_threshold, ExecutionFailureTracker, ExecutionSuppression,
    },
};

pub(crate) fn retain_active_paths<'a>(
    tracker: &mut ExecutionFailureTracker,
    paths: impl IntoIterator<Item = &'a str>,
) {
    if !tracker.is_empty() {
        let keys = paths
            .into_iter()
            .map(|path| normalize_path_slashes(path).into_owned())
            .collect::<BTreeSet<_>>();
        tracker.retain_keys(&keys);
    }
}

/// Emit the warning once per suppressed executable. Callers still decide how
/// to count skipped targets and which failures count toward suppression.
pub(crate) fn check_process_suppression(
    tracker: &mut ExecutionFailureTracker,
    feature: ActionLogFeature,
    feature_name: &str,
    process_id: u32,
    process_name: &str,
    executable_path: &str,
    action_log: &mut ActionLog,
) -> ExecutionSuppression {
    let suppression = tracker.process_suppression(executable_path);
    if suppression.newly_suppressed {
        action_log.record(
            feature,
            Some(process_id),
            process_name,
            ActionLogResult::Skipped,
            format!(
                "Stopped retrying {feature_name} after {} failed attempts.",
                execution_failure_suppression_threshold(),
            ),
        );
    }
    suppression
}

/// Keep the first failure for status while counting every failure in the pass.
#[derive(Default)]
pub(crate) struct PriorityFailures {
    pub(crate) count: usize,
    pub(crate) last_error: Option<String>,
}

impl PriorityFailures {
    pub(crate) fn record(
        &mut self,
        feature: ActionLogFeature,
        action: &str,
        process_id: u32,
        process_name: &str,
        error: impl Display,
        action_log: Option<&mut ActionLog>,
    ) {
        self.count += 1;
        if self.last_error.is_none() || action_log.is_some() {
            let message = error.to_string();
            self.last_error.get_or_insert_with(|| {
                process_failure_message(action, process_id, process_name, &message)
            });
            if let Some(action_log) = action_log {
                action_log.record(
                    feature,
                    Some(process_id),
                    process_name,
                    ActionLogResult::Failed,
                    message,
                );
            }
        }
    }
}

pub(crate) fn process_failure_message(
    action: &str,
    process_id: u32,
    process_name: &str,
    message: &str,
) -> String {
    format!("{action} {process_name} ({process_id}): {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_skips_paths_until_a_failure_is_tracked() {
        let mut tracker = ExecutionFailureTracker::default();
        retain_active_paths(
            &mut tracker,
            std::iter::once_with(|| panic!("An empty tracker needs no paths")),
        );

        tracker.record_process_failure(r"C:\Tools\app.exe");
        tracker.record_process_failure(r"C:\Games\app.exe");
        retain_active_paths(&mut tracker, ["C:/Tools/app.exe"]);

        assert!(tracker.has_key_failure(r"C:\Tools\app.exe"));
        assert!(!tracker.has_key_failure(r"C:\Games\app.exe"));
    }

    #[test]
    fn failure_summary_preserves_the_first_error_and_optional_logging() {
        let mut failures = PriorityFailures::default();
        let mut log = ActionLog::new(8);
        failures.record(
            ActionLogFeature::ThreadPriority,
            "Restore",
            42,
            "app.exe",
            "Restore failed.",
            None,
        );
        failures.record(
            ActionLogFeature::ThreadPriority,
            "Apply",
            43,
            "game.exe",
            "Apply failed.",
            Some(&mut log),
        );

        assert_eq!(failures.count, 2);
        assert_eq!(
            failures.last_error.as_deref(),
            Some("Restore app.exe (42): Restore failed.")
        );
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::ThreadPriority);
        assert_eq!(entries[0].process_id, Some(43));
        assert_eq!(entries[0].result, ActionLogResult::Failed);
        assert_eq!(entries[0].reason, "Apply failed.");
    }
}
