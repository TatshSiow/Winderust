//! Convert a completed selection into active identities and ordered, unsuppressed claims.
//! The controller reopens and verifies the process before making any change.
use super::priority_failures::check_process_suppression;
use crate::{
    action_log::{ActionLog, ActionLogFeature},
    config::ProcessGuardSettings,
    control::process::{ProcessControlTarget, ProcessTargetKey},
    features::priority_control::{retain_active_paths, PriorityTarget, PriorityTargets},
    rules::ExecutionFailureTracker,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub(super) fn control_target<P>(
    target: &PriorityTarget<'_, P>,
    guard: &ProcessGuardSettings,
) -> ProcessControlTarget {
    ProcessControlTarget::automatic(
        target.process.id,
        target.process.name.clone(),
        PathBuf::from(target.path.as_ref()),
        target.creation_time,
    )
    .with_process_guard(guard)
}

pub(super) fn prepare<'a, P>(
    mut targets: PriorityTargets<'a, P>,
    tracker: &mut ExecutionFailureTracker,
    feature: ActionLogFeature,
    feature_name: &str,
    action_log: &mut ActionLog,
) -> PriorityPlan<'a, P> {
    retain_active_paths(
        tracker,
        targets.by_pid.values().map(|target| target.path.as_ref()),
    );
    let mut active = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    targets.by_pid.retain(|&id, target| {
        // Suppression defers another attempt. It must never relinquish an
        // existing policy claim or its recovery record.
        active.insert(ProcessTargetKey::new(
            id,
            target.creation_time,
            Path::new(target.path.as_ref()),
        ));
        let suppression = check_process_suppression(
            tracker,
            feature,
            feature_name,
            id,
            &target.process.name,
            &target.path,
            action_log,
        );
        if suppression.newly_suppressed {
            excluded.insert(target.path.to_string());
        }
        if suppression.suppressed {
            targets.skipped_processes += 1;
        }
        !suppression.suppressed
    });
    PriorityPlan {
        scanned_processes: targets.scanned_processes,
        active,
        pending: targets.by_pid.into_values(),
        skipped_processes: targets.skipped_processes,
        auto_excluded_processes: excluded.into_iter().collect(),
        observations_complete: targets.observations_complete,
    }
}

pub(super) struct PriorityPlan<'a, P> {
    pub scanned_processes: usize,
    pub active: BTreeSet<ProcessTargetKey>,
    pub pending: std::collections::btree_map::IntoValues<u32, PriorityTarget<'a, P>>,
    pub skipped_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub observations_complete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::IoPrioritySettings,
        features::priority_control::{io_priority, sibling_processes, PriorityCheckCache},
    };

    #[test]
    fn suppression_keeps_each_instance_active_and_excludes_the_path_once() {
        let mut observations = sibling_processes();
        let guard = ProcessGuardSettings::default();
        let settings = IoPrioritySettings {
            enabled: true,
            foreground_detection_enabled: false,
            visible_window_detection_enabled: false,
            ..Default::default()
        };
        let scan = io_priority::scan(&settings, &guard, true, None, &mut observations)
            .unwrap_or_else(|pause| panic!("{}", pause.reason));
        let mut tracker = ExecutionFailureTracker::default();
        let path = r"C:\Apps\app.exe";
        for _ in 0..crate::rules::execution_failure_suppression_threshold() {
            tracker.record_process_failure(path);
        }
        let targets = scan
            .select(
                &mut observations,
                &PriorityCheckCache::default(),
                &tracker,
                |_, _, allow| allow.then_some(()),
                |_| false,
            )
            .unwrap();
        assert!(targets.contains_instance(42, 420));
        assert!(!targets.contains_instance(42, 421));
        let plan = prepare(
            targets,
            &mut tracker,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            &mut ActionLog::default(),
        );
        assert_eq!(plan.skipped_processes, 2);
        assert_eq!(plan.auto_excluded_processes, [path]);
        assert_eq!(plan.pending.len(), 0);
        assert_eq!(
            plan.active,
            BTreeSet::from([
                ProcessTargetKey::new(42, 420, Path::new(path)),
                ProcessTargetKey::new(43, 430, Path::new(path)),
            ])
        );
    }
}
