use crate::runtime::observations::ExecutableObservations;
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{
        normalize_path_slashes, ProcessGuardSettings, ProcessThreadPrioritySetting,
        ThreadPrioritySettings,
    },
    control::{
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
        thread_priority::{
            thread_priority_is_actionable, ThreadInventory, ThreadPriorityApplyOutcome,
            ThreadPriorityClaim, ThreadPriorityController, ThreadPriorityPreservation,
            ThreadPriorityReleaseSummary,
        },
    },
    features::record_process_mutation_failure,
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::{
    classification::PriorityClassifier,
    failures::{check_process_suppression, retain_active_paths, PriorityFailures},
    PriorityProcessTier,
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

#[derive(Clone, Copy)]
struct CheckedPolicy {
    priority: ProcessThreadPrioritySetting,
    preservation: ThreadPriorityPreservation,
    only_preserved: bool,
}

impl CheckedPolicy {
    fn reusable(
        &self,
        priority: ProcessThreadPrioritySetting,
        preservation: ThreadPriorityPreservation,
        path: &str,
        failures: &ExecutionFailureTracker,
    ) -> bool {
        self.priority == priority
            && self.preservation == preservation
            && (failures.is_empty()
                || !failures.has_key_failure(normalize_path_slashes(path).as_ref()))
    }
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
        if !automation_enabled {
            let failures = record_release(
                controller.release_all_policy(),
                action_log,
                "automation disabled",
                true,
            );
            self.failure_suppression.clear();
            return inactive_snapshot(failures);
        }
        if !settings.enabled {
            let failures = record_release(
                controller.release_all_policy(),
                action_log,
                "Thread Priority disabled",
                true,
            );
            self.failure_suppression.clear();
            return inactive_snapshot(failures);
        }

        let requires_focus = settings.foreground_detection_enabled
            && (settings.child_protection.focused_app_children
                || settings.foreground_priority != settings.background_priority);
        if requires_focus && foreground_process_id.is_none() {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown", None);
        }

        let current_process_id = std::process::id();
        let current_session_id = if allow_cross_session_process_control {
            None
        } else {
            let Some(session_id) = observations.current_session_id() else {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    "current Windows session is unknown",
                    None,
                );
            };
            Some(session_id)
        };

        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    "process list unavailable",
                    Some(error),
                );
            }
        };
        let foreground_executable_path = foreground_process_id
            .filter(|_| settings.foreground_detection_enabled)
            .and_then(|id| observations.foreground_path_in(&processes, id));
        let foreground_process_id =
            foreground_process_id.filter(|_| foreground_executable_path.is_some());
        let focus_unknown =
            settings.foreground_detection_enabled && foreground_process_id.is_none();
        if focus_unknown && requires_focus {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown", None);
        }

        let scanned_processes = processes.len();
        let Ok(visible_processes) = observations
            .priority_visible_processes(&processes, settings.visible_window_detection_enabled)
        else {
            return self.paused_snapshot(
                controller,
                action_log,
                "visible windows are unavailable",
                None,
            );
        };
        let mut classifier = PriorityClassifier::new(
            observations,
            &processes,
            foreground_process_id,
            foreground_executable_path.as_deref(),
            &visible_processes,
            settings.visible_window_detection_enabled,
            settings.child_protection,
        );
        let mut targets = BTreeMap::<ProcessTargetKey, AutomaticTarget<'_>>::new();
        let target_filter =
            super::PriorityTargetFilter::new(current_process_id, current_session_id, process_guard);
        for (index, process) in processes.iter().enumerate() {
            if !target_filter
                .allows_thread_control(process, || classifier.builtin_name(index, process))
            {
                continue;
            }
            let (Some(executable_path), Some(creation_time)) =
                (process.image_path.as_deref(), process.creation_time)
            else {
                continue;
            };
            let Some(path) = executable_path.to_str() else {
                continue;
            };
            let Some((tier, allow_default)) = classifier.classify(index, process, executable_path)
            else {
                continue;
            };
            let policy = priority_policy(settings, path, tier, allow_default);
            if focus_unknown
                && policy
                    != priority_policy(
                        settings,
                        path,
                        PriorityProcessTier::Foreground,
                        allow_default,
                    )
            {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    "foreground app is unknown",
                    None,
                );
            }
            let Some((priority, preservation)) = policy else {
                continue;
            };
            let target = ProcessControlTarget::automatic(
                process.id,
                process.name.clone(),
                executable_path.to_path_buf(),
                creation_time,
            )
            .with_process_guard(process_guard);
            targets.insert(
                target.key(),
                AutomaticTarget {
                    claim: ThreadPriorityClaim {
                        target,
                        owner: ControlOwner::ThreadPriority,
                        priority,
                        preservation,
                    },
                    process_name: process.name.clone(),
                    executable_path: path,
                },
            );
        }

        retain_active_paths(
            &mut self.failure_suppression,
            targets.values().map(|target| target.executable_path),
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
            let process_id = target.claim.target.id;
            if self.is_process_suppressed(
                process_id,
                &target.process_name,
                target.executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            let priority = target.claim.priority;
            let preservation = target.claim.preservation;
            // Outcomes for earlier instances can change this path's failure state.
            if let Some(checked) = target.reusable_check(&key, previous, &self.failure_suppression)
            {
                skipped_processes += usize::from(checked.only_preserved);
                self.checked.insert(key, checked);
                continue;
            }
            match controller.apply_policy_claim(
                &mut inventory,
                target.claim,
                allow_cross_session_process_control,
            ) {
                Ok(outcome) => {
                    applied_threads += outcome.applied_threads;
                    let only_preserved = process_was_only_preserved(outcome);
                    skipped_processes += usize::from(only_preserved);
                    if outcome != ThreadPriorityApplyOutcome::default() {
                        self.checked.insert(
                            key,
                            CheckedPolicy {
                                priority,
                                preservation,
                                only_preserved,
                            },
                        );
                    }
                    self.failure_suppression
                        .clear_process_failure(target.executable_path);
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
                        .suppress_process_failure(target.executable_path);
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
                        target.executable_path,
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

struct AutomaticTarget<'a> {
    claim: ThreadPriorityClaim,
    process_name: String,
    executable_path: &'a str,
}

impl AutomaticTarget<'_> {
    fn reusable_check(
        &self,
        key: &ProcessTargetKey,
        previous: Option<&BTreeMap<ProcessTargetKey, CheckedPolicy>>,
        failures: &ExecutionFailureTracker,
    ) -> Option<CheckedPolicy> {
        previous?.get(key).copied().filter(|checked| {
            checked.reusable(
                self.claim.priority,
                self.claim.preservation,
                self.executable_path,
                failures,
            )
        })
    }
}

fn thread_discovery_plan(
    targets: &BTreeMap<ProcessTargetKey, AutomaticTarget<'_>>,
    previous: Option<&BTreeMap<ProcessTargetKey, CheckedPolicy>>,
    failures: &ExecutionFailureTracker,
) -> (BTreeSet<ProcessTargetKey>, usize) {
    let mut discovery_targets = 0;
    let active_targets = targets
        .iter()
        .map(|(key, target)| {
            let suppressed = !failures.is_empty()
                && failures
                    .is_key_suppressed(normalize_path_slashes(target.executable_path).as_ref());
            if !suppressed && target.reusable_check(key, previous, failures).is_none() {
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

fn priority_policy(
    settings: &ThreadPrioritySettings,
    executable_path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessThreadPrioritySetting, ThreadPriorityPreservation)> {
    let priority = settings
        .override_for(
            executable_path,
            tier == PriorityProcessTier::Foreground,
            tier == PriorityProcessTier::VisibleWindow,
            &ExecutableObservations,
        )
        .unwrap_or_else(|| {
            allow_default.then(|| {
                tier.select(
                    settings.foreground_priority,
                    settings.visible_window_priority,
                    settings.background_priority,
                )
            })
        })?;
    thread_priority_is_actionable(priority)
        .then(|| (priority, preservation_for_tier(settings, tier)))
}

fn preservation_for_tier(
    settings: &ThreadPrioritySettings,
    tier: PriorityProcessTier,
) -> ThreadPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            ThreadPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            ThreadPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            ThreadPriorityPreservation::PreserveLower
        }
        _ => ThreadPriorityPreservation::Exact,
    }
}

fn process_was_only_preserved(outcome: ThreadPriorityApplyOutcome) -> bool {
    outcome.applied_threads == 0 && outcome.unchanged_threads == 0 && outcome.preserved_threads > 0
}

#[cfg(test)]
mod tests {
    use crate::foreground::is_foreground_process;
    use std::path::Path;

    use super::*;

    #[test]
    fn focus_reuse_checks_the_policy_and_only_the_matching_failure_path() {
        let priority = ProcessThreadPrioritySetting::BelowNormal;
        let exact = ThreadPriorityPreservation::Exact;
        let checked = CheckedPolicy {
            priority,
            preservation: exact,
            only_preserved: false,
        };
        let mut failures = ExecutionFailureTracker::default();
        failures.suppress_process_failure(r"C:\denied.exe");
        let path = r"C:\active.exe";
        assert!(checked.reusable(priority, exact, path, &failures));
        assert!(!checked.reusable(ProcessThreadPrioritySetting::Idle, exact, path, &failures));
        assert!(!checked.reusable(
            priority,
            ThreadPriorityPreservation::PreserveHigher,
            path,
            &failures
        ));
        failures.record_process_failure("C:/active.exe");
        assert!(!checked.reusable(priority, exact, path, &failures));
    }

    #[test]
    fn discovery_plan_counts_changed_targets_with_current_failure_state() {
        let normal = ProcessThreadPrioritySetting::Normal;
        let changed = ProcessThreadPrioritySetting::AboveNormal;
        let exact = ThreadPriorityPreservation::Exact;
        let path = r"C:\Apps\active.exe";
        let blocked = r"C:\Apps\blocked.exe";
        let make_target = |id, executable_path: &'static str, priority| {
            let target = ProcessControlTarget::automatic(
                id,
                "app.exe".to_owned(),
                executable_path.into(),
                1,
            );
            (
                target.key(),
                AutomaticTarget {
                    claim: ThreadPriorityClaim {
                        target,
                        owner: ControlOwner::ThreadPriority,
                        priority,
                        preservation: exact,
                    },
                    process_name: "app.exe".to_owned(),
                    executable_path,
                },
            )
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
                (
                    key,
                    CheckedPolicy {
                        priority: normal,
                        preservation: exact,
                        only_preserved: false,
                    },
                )
            })
            .collect();
        let mut failures = ExecutionFailureTracker::default();
        failures.suppress_process_failure(blocked);
        let (active, count) = thread_discovery_plan(&targets, Some(&previous), &failures);
        assert_eq!(active, targets.keys().cloned().collect());
        assert_eq!(count, 1);
        assert_eq!(thread_discovery_plan(&targets, None, &failures).1, 6);

        failures.record_process_failure(path);
        let (key, target) = targets.iter().nth(1).unwrap();
        assert!(target
            .reusable_check(key, Some(&previous), &failures)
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

    #[test]
    fn preservation_direction_matches_the_visible_tier_contract() {
        let settings = ThreadPrioritySettings {
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            ..Default::default()
        };
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::Foreground),
            ThreadPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::VisibleWindow),
            ThreadPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            preservation_for_tier(&settings, PriorityProcessTier::Background),
            ThreadPriorityPreservation::PreserveLower
        );
    }
}
