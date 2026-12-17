//! Reconcile selected Thread Priority targets through the verified thread controller.
use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{ProcessGuardSettings, ThreadPrioritySettings},
    control::{
        process::{ControlOwner, ProcessControlTarget, ProcessTargetKey},
        thread_priority::{
            ThreadInventory, ThreadPriorityClaim, ThreadPriorityController,
            ThreadPriorityReleaseSummary,
        },
    },
    features::{
        priority_control::{
            retain_active_paths,
            thread_priority::{select, CheckedPolicy, ThreadPriorityTarget},
            Selection,
        },
        record_process_mutation_failure,
    },
    process_values::ProcessControlError,
    rules::ExecutionFailureTracker,
    runtime::{
        automation::priority_failures::{check_process_suppression, PriorityFailures},
        observations::CycleObservations,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadPrioritySnapshot {
    pub enabled: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct ThreadPriorityManager {
    failure_suppression: ExecutionFailureTracker,
    non_release_failures: PriorityFailures,
    checked: BTreeMap<ProcessTargetKey, CheckedPolicy>,
}

impl ThreadPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "policy reconciliation needs settings, observations, controller, and reporting"
    )]
    pub fn update(
        &mut self,
        controller: &mut ThreadPriorityController,
        settings: &ThreadPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
        focus_only: bool,
    ) -> ThreadPrioritySnapshot {
        let previous = std::mem::take(&mut self.checked);
        let previous = focus_only.then_some(&previous);
        self.non_release_failures = PriorityFailures::default();
        let (targets, scanned_processes) = match select(
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
        ) {
            Selection::Disabled(reason) => {
                let failures =
                    record_release(controller.release_all_policy(), action_log, reason, true);
                self.failure_suppression.clear();
                return inactive_snapshot(failures);
            }
            Selection::Paused(reason, error) => {
                return self.paused_snapshot(controller, action_log, reason, error);
            }
            Selection::Ready {
                targets,
                scanned_processes,
            } => (targets, scanned_processes),
        };
        let targets = targets
            .into_iter()
            .map(|target| (target_key(&target), target))
            .collect::<BTreeMap<_, _>>();
        retain_active_paths(
            &mut self.failure_suppression,
            targets
                .values()
                .map(|target| target.executable_path.as_str()),
        );
        let (active_targets, discovery_targets) =
            thread_discovery_plan(&targets, previous, &self.failure_suppression);
        let release = record_release(
            controller.release_policy_except(&active_targets),
            action_log,
            "process is excluded or no longer matches Thread Priority defaults",
            true,
        );
        let mut failures = PriorityFailures::default();
        let mut skipped_processes = 0;
        let mut applied_threads = 0;
        let mut auto_excluded_processes = BTreeSet::new();

        let mut inventory = ThreadInventory::for_policy(discovery_targets);
        for (key, target) in targets {
            let process_id = target.process_id;
            if self.is_process_suppressed(
                process_id,
                &target.process_name,
                &target.executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            // Earlier instances can change the path's failure state after discovery planning.
            if let Some(checked) = target.reusable_check(
                previous.and_then(|checked| checked.get(&key)),
                &self.failure_suppression,
            ) {
                skipped_processes += usize::from(checked.only_preserved);
                self.checked.insert(key, checked);
                continue;
            }
            let claim = ThreadPriorityClaim {
                target: ProcessControlTarget::automatic(
                    process_id,
                    target.process_name.clone(),
                    PathBuf::from(&target.executable_path),
                    target.creation_time,
                )
                .with_process_guard(process_guard),
                owner: ControlOwner::ThreadPriority,
                priority: target.priority,
                preservation: target.preservation,
            };
            match controller.apply_policy_claim(
                &mut inventory,
                claim,
                allow_cross_session_process_control,
            ) {
                Ok(outcome) => {
                    applied_threads += outcome.applied_threads;
                    if let Some(checked) = target.verified_check(outcome) {
                        skipped_processes += usize::from(checked.only_preserved);
                        self.checked.insert(key, checked);
                    }
                    self.failure_suppression
                        .clear_process_failure(&target.executable_path);
                }
                Err(error) if inventory.failed() => {
                    // A shared observation failure is not a failure of any application.
                    failures.count += 1;
                    failures.last_error.get_or_insert_with(|| error.to_string());
                    break;
                }
                Err(ProcessControlError::ProcessExited) => skipped_processes += 1,
                Err(ProcessControlError::AccessDenied(message)) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .suppress_process_failure(&target.executable_path);
                    action_log.record(
                        ActionLogFeature::ThreadPriority,
                        Some(process_id),
                        target.process_name,
                        ActionLogResult::Skipped,
                        message,
                    );
                }
                Err(error) => {
                    record_process_mutation_failure(
                        &mut self.failure_suppression,
                        &target.executable_path,
                        &error,
                    );
                    failures.record(
                        ActionLogFeature::ThreadPriority,
                        "Apply",
                        process_id,
                        &target.process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }
        if applied_threads > 0 {
            action_log.record(
                ActionLogFeature::ThreadPriority,
                None,
                "",
                ActionLogResult::Applied,
                format!("Priority updated for {applied_threads} thread(s)."),
            );
        }

        self.non_release_failures = failures;
        self.with_release_failures(
            ThreadPrioritySnapshot {
                enabled: true,
                scanned_processes,
                adjusted_processes: controller.policy_managed_process_count(),
                skipped_processes,
                auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
                observation_paused: inventory.failed(),
                ..Default::default()
            },
            release,
        )
    }

    pub(crate) fn report_release_retry(
        &self,
        controller: &ThreadPriorityController,
        summary: ThreadPriorityReleaseSummary,
        mut status: ThreadPrioritySnapshot,
        action_log: &mut ActionLog,
    ) -> ThreadPrioritySnapshot {
        let release = record_release(summary, action_log, "restoration retry completed", false);
        status.auto_excluded_processes.clear();
        if status.enabled && !status.observation_paused {
            status.adjusted_processes = controller.policy_managed_process_count();
        }
        self.with_release_failures(status, release)
    }

    fn with_release_failures(
        &self,
        mut status: ThreadPrioritySnapshot,
        release: PriorityFailures,
    ) -> ThreadPrioritySnapshot {
        status.failed_processes = release.count + self.non_release_failures.count;
        status.last_error = release
            .last_error
            .or_else(|| self.non_release_failures.last_error.clone());
        status
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut ThreadPriorityController,
        action_log: &mut ActionLog,
    ) -> ThreadPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        ThreadPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, "power source is unknown", None)
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut ThreadPriorityController,
        action_log: &mut ActionLog,
        reason: &str,
        observation_error: Option<String>,
    ) -> ThreadPrioritySnapshot {
        self.checked.clear();
        self.non_release_failures.last_error = observation_error;
        self.with_release_failures(
            ThreadPrioritySnapshot {
                enabled: true,
                observation_paused: true,
                ..Default::default()
            },
            record_release(controller.release_all_policy(), action_log, reason, true),
        )
    }

    fn is_process_suppressed(
        &mut self,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = check_process_suppression(
            &mut self.failure_suppression,
            ActionLogFeature::ThreadPriority,
            "Thread Priority",
            process_id,
            process_name,
            executable_path,
            action_log,
        );
        if suppression.newly_suppressed {
            auto_excluded_processes.insert(executable_path.to_owned());
        }
        suppression.suppressed
    }
}

fn target_key(target: &ThreadPriorityTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
}

fn thread_discovery_plan(
    targets: &BTreeMap<ProcessTargetKey, ThreadPriorityTarget>,
    previous: Option<&BTreeMap<ProcessTargetKey, CheckedPolicy>>,
    failures: &ExecutionFailureTracker,
) -> (BTreeSet<ProcessTargetKey>, usize) {
    let mut discovery_targets = 0;
    let active_targets = targets
        .iter()
        .map(|(key, target)| {
            if target.needs_discovery(previous.and_then(|checks| checks.get(key)), failures) {
                discovery_targets += 1;
            }
            key.clone()
        })
        .collect();
    (active_targets, discovery_targets)
}

fn inactive_snapshot(failures: PriorityFailures) -> ThreadPrioritySnapshot {
    ThreadPrioritySnapshot {
        failed_processes: failures.count,
        last_error: failures.last_error,
        ..Default::default()
    }
}

fn record_release(
    summary: ThreadPriorityReleaseSummary,
    action_log: &mut ActionLog,
    reason: &str,
    report_failures: bool,
) -> PriorityFailures {
    let mut failures = PriorityFailures::default();
    for failure in summary.failures {
        failures.record(
            ActionLogFeature::ThreadPriority,
            "Restore",
            failure.process_id,
            &failure.process_name,
            format_args!("Thread {}: {}", failure.thread_id, failure.error),
            report_failures.then_some(&mut *action_log),
        );
    }
    if summary.restored_threads > 0 {
        action_log.record(
            ActionLogFeature::ThreadPriority,
            None,
            "",
            ActionLogResult::Restored,
            format!(
                "Restored thread priority for {} thread(s): {reason}.",
                summary.restored_threads
            ),
        );
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::ProcessThreadPrioritySetting,
        foreground::is_foreground_process,
        process_values::{ThreadPriorityApplyOutcome, ThreadPriorityPreservation},
    };
    #[test]
    fn discovery_plan_counts_changed_targets_with_current_failure_state() {
        let normal = ProcessThreadPrioritySetting::Normal;
        let changed = ProcessThreadPrioritySetting::AboveNormal;
        let exact = ThreadPriorityPreservation::Exact;
        let path = r"C:\Apps\active.exe";
        let blocked = r"C:\Apps\blocked.exe";
        let make_target = |id, executable_path: &str, priority| {
            let target = ThreadPriorityTarget {
                process_id: id,
                creation_time: 1,
                priority,
                preservation: exact,
                process_name: "app.exe".to_owned(),
                executable_path: executable_path.to_owned(),
            };
            (target_key(&target), target)
        };
        let mut targets: BTreeMap<_, _> =
            (1..=6).map(|pid| make_target(pid, path, normal)).collect();
        targets.extend([
            make_target(1, path, changed),
            make_target(7, blocked, normal),
        ]);
        let previous = targets
            .keys()
            .cloned()
            .map(|key| {
                let (_, previous) = make_target(key.id, path, normal);
                let checked = previous
                    .verified_check(ThreadPriorityApplyOutcome {
                        unchanged_threads: 1,
                        ..Default::default()
                    })
                    .unwrap();
                (key, checked)
            })
            .collect::<BTreeMap<_, _>>();
        let mut failures = ExecutionFailureTracker::default();
        failures.suppress_process_failure(blocked);
        let (active, count) = thread_discovery_plan(&targets, Some(&previous), &failures);
        assert_eq!(active, targets.keys().cloned().collect());
        assert_eq!(count, 1);
        assert_eq!(thread_discovery_plan(&targets, None, &failures).1, 6);

        failures.record_process_failure(path);
        let (key, target) = targets.iter().nth(1).unwrap();
        assert!(target
            .reusable_check(previous.get(key), &failures)
            .is_none());
        assert_eq!(
            thread_discovery_plan(&targets, Some(&previous), &failures).1,
            6
        );
    }

    #[test]
    fn quiet_restoration_updates_current_status_and_preserves_failure_history() {
        use crate::control::thread_priority::ThreadPriorityReleaseFailure;

        let manager = ThreadPriorityManager::default();
        let controller = ThreadPriorityController::default();
        let mut log = ActionLog::new(4);
        let failure = |message: &str| ThreadPriorityReleaseSummary {
            failures: vec![ThreadPriorityReleaseFailure {
                process_id: 42,
                process_name: "app.exe".to_owned(),
                thread_id: 43,
                error: ProcessControlError::Failed(message.to_owned()),
            }],
            ..Default::default()
        };
        let initial = record_release(failure("initial failure"), &mut log, "disabled", true);
        let status = manager.report_release_retry(
            &controller,
            failure("retry failure"),
            inactive_snapshot(initial),
            &mut log,
        );
        assert_eq!(status.failed_processes, 1);
        assert_eq!(
            status.last_error.as_deref(),
            Some("Restore app.exe (42): Thread 43: retry failure")
        );

        let status = manager.report_release_retry(
            &controller,
            ThreadPriorityReleaseSummary {
                restored_threads: 1,
                ..Default::default()
            },
            status,
            &mut log,
        );
        assert_eq!(status.failed_processes, 0);
        assert_eq!(status.last_error, None);
        let history = &log.summaries()[&ActionLogFeature::ThreadPriority];
        assert_eq!(history.failed_actions, 1);
        assert_eq!(
            history.last_failed.as_ref().unwrap().reason,
            "Thread 43: initial failure"
        );
        assert_eq!(
            history.last_success.as_ref().unwrap().result,
            ActionLogResult::Restored
        );
    }

    #[test]
    fn foreground_matching_uses_pid_or_same_executable_path() {
        let foreground = Path::new(r"C:\Apps\Foreground\app.exe");

        assert!(is_foreground_process(
            7,
            Path::new(r"D:\Other\app.exe"),
            Some(7),
            Some(foreground),
        ));
        assert!(is_foreground_process(
            8,
            foreground,
            Some(7),
            Some(foreground),
        ));
        assert!(!is_foreground_process(
            8,
            Path::new(r"D:\Other\app.exe"),
            Some(7),
            Some(foreground),
        ));
    }

    #[test]
    fn repeated_failures_emit_one_thread_priority_auto_exclusion_and_success_resets_it() {
        let mut manager = ThreadPriorityManager::default();
        let mut log = ActionLog::new(8);
        let mut auto_excluded = BTreeSet::new();
        let path = r"C:\Apps\app.exe";

        manager.failure_suppression.record_process_failure(path);
        manager
            .failure_suppression
            .record_process_failure(r"C:/Apps/app.exe");
        assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
        manager.failure_suppression.record_process_failure(path);
        assert!(manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
        assert!(manager.is_process_suppressed(
            43,
            "app.exe",
            r"C:/Apps/app.exe",
            &mut log,
            &mut auto_excluded,
        ));
        assert_eq!(auto_excluded, BTreeSet::from([path.to_owned()]));
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].feature, ActionLogFeature::ThreadPriority);

        manager.failure_suppression.clear_process_failure(path);
        auto_excluded.clear();
        assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
    }
}
