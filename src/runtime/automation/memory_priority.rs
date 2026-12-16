//! Apply a complete Memory Priority selection and report owned changes and pending releases.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{MemoryPrioritySettings, ProcessGuardSettings},
    control::{
        memory_priority::{
            MemoryPriorityApplyOutcome, MemoryPriorityClaim, MemoryPriorityController,
            MemoryPriorityReleaseSummary,
        },
        process::{ControlOwner, ProcessControlTarget, ProcessTargetKey},
    },
    features::{
        priority_control::{
            memory_priority::{select, MemoryPriorityTarget},
            retain_active_paths, Selection,
        },
        record_process_mutation_failure,
    },
    foreground::process_count_label,
    process_values::ProcessControlError,
    rules::ExecutionFailureTracker,
    runtime::{
        automation::priority_failures::{check_process_suppression, PriorityFailures},
        observations::CycleObservations,
    },
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryPrioritySnapshot {
    pub enabled: bool,
    pub observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct MemoryPriorityManager {
    failure_suppression: ExecutionFailureTracker,
    static_base_failures: MemoryPriorityFailures,
    static_observed_targets: bool,
}

impl MemoryPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the manager coordinates the shared observations and controller"
    )]
    pub fn update_rules(
        &mut self,
        controller: &mut MemoryPriorityController,
        settings: &MemoryPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> MemoryPrioritySnapshot {
        let targets = match select(
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
        ) {
            Selection::Disabled(reason) => {
                return self.disabled_snapshot(
                    controller,
                    ControlOwner::MemoryPriority,
                    ActionLogFeature::MemoryPriority,
                    action_log,
                    reason,
                );
            }
            Selection::Paused(reason, error) => {
                return self.paused_snapshot(
                    controller,
                    ControlOwner::MemoryPriority,
                    ActionLogFeature::MemoryPriority,
                    action_log,
                    reason,
                    error,
                );
            }
            Selection::Ready { targets, .. } => targets,
        };
        self.apply_targets(
            controller,
            ControlOwner::MemoryPriority,
            targets,
            process_guard,
            allow_cross_session_process_control,
            ActionLogFeature::MemoryPriority,
            action_log,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the manager keeps owner, access, and reporting context explicit"
    )]
    fn apply_targets(
        &mut self,
        controller: &mut MemoryPriorityController,
        owner: ControlOwner,
        targets: Vec<MemoryPriorityTarget>,
        process_guard: &ProcessGuardSettings,
        allow_cross_session_process_control: bool,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
    ) -> MemoryPrioritySnapshot {
        let active_targets = targets
            .iter()
            .map(memory_priority_target_key)
            .collect::<BTreeSet<_>>();
        retain_active_paths(
            &mut self.failure_suppression,
            targets.iter().map(|target| target.executable_path.as_str()),
        );

        let mut failures = MemoryPriorityFailures::default();
        self.merge_release_summary(
            controller.release_policy_except(owner, &active_targets),
            action_log_feature,
            action_log,
            "process no longer matches a memory priority target",
            &mut failures,
        );
        let mut skipped_processes = 0;
        let mut applied_processes = 0;
        let mut auto_excluded_processes = BTreeSet::new();

        for target in targets {
            if self.is_executable_path_suppressed(
                target.process_id,
                &target.process_name,
                &target.executable_path,
                action_log_feature,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }

            let claim = MemoryPriorityClaim {
                target: ProcessControlTarget::automatic(
                    target.process_id,
                    target.process_name.clone(),
                    PathBuf::from(&target.executable_path),
                    target.creation_time,
                )
                .with_process_guard(process_guard),
                owner,
                priority: target.priority,
                preservation: target.preservation,
            };
            match controller.apply_policy_claim(claim, allow_cross_session_process_control) {
                Ok(MemoryPriorityApplyOutcome::Applied) => {
                    applied_processes += 1;
                    self.clear_process_failure(&target.executable_path);
                }
                Ok(
                    MemoryPriorityApplyOutcome::Unchanged | MemoryPriorityApplyOutcome::Shadowed,
                ) => {
                    self.clear_process_failure(&target.executable_path);
                }
                Ok(MemoryPriorityApplyOutcome::Preserved) => {
                    skipped_processes += 1;
                    self.clear_process_failure(&target.executable_path);
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                }
                Err(ProcessControlError::AccessDenied(message)) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .suppress_process_failure(&target.executable_path);
                    action_log.record(
                        action_log_feature,
                        Some(target.process_id),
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
                    failures.status.record(
                        action_log_feature,
                        "Apply",
                        target.process_id,
                        &target.process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }
        if applied_processes > 0 {
            action_log.record(
                action_log_feature,
                None,
                "",
                ActionLogResult::Applied,
                memory_priority_apply_summary_message(applied_processes),
            );
        }

        let status = MemoryPrioritySnapshot {
            enabled: true,
            adjusted_processes: controller.policy_managed_process_count(owner),
            skipped_processes,
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
            ..Default::default()
        };
        self.finish_snapshot(controller, owner, status, failures, true)
    }

    fn disabled_snapshot(
        &mut self,
        controller: &mut MemoryPriorityController,
        owner: ControlOwner,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> MemoryPrioritySnapshot {
        let mut failures = MemoryPriorityFailures::default();
        self.merge_release_summary(
            controller.release_all_policy(owner),
            action_log_feature,
            action_log,
            reason,
            &mut failures,
        );
        self.failure_suppression.clear();
        self.finish_snapshot(
            controller,
            owner,
            MemoryPrioritySnapshot::default(),
            failures,
            false,
        )
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut MemoryPriorityController,
        action_log: &mut ActionLog,
    ) -> MemoryPrioritySnapshot {
        MemoryPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(
                controller,
                ControlOwner::MemoryPriority,
                ActionLogFeature::MemoryPriority,
                action_log,
                "power source is unknown",
                None,
            )
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut MemoryPriorityController,
        owner: ControlOwner,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
        reason: &str,
        error: Option<String>,
    ) -> MemoryPrioritySnapshot {
        let mut failures = MemoryPriorityFailures::default();
        self.merge_release_summary(
            controller.release_all_policy(owner),
            action_log_feature,
            action_log,
            reason,
            &mut failures,
        );
        if let Some(error) = error {
            failures.status.count += 1;
            failures.status.last_error.get_or_insert(error);
        }
        let status = MemoryPrioritySnapshot {
            enabled: true,
            observation_paused: true,
            ..Default::default()
        };
        self.finish_snapshot(controller, owner, status, failures, false)
    }

    fn finish_snapshot(
        &mut self,
        controller: &MemoryPriorityController,
        owner: ControlOwner,
        mut status: MemoryPrioritySnapshot,
        mut failures: MemoryPriorityFailures,
        observed_targets: bool,
    ) -> MemoryPrioritySnapshot {
        if owner == ControlOwner::MemoryPriority {
            self.static_observed_targets = observed_targets;
            let first_release_error = failures.first_release_error.take();
            self.static_base_failures = failures;
            let mut status = self.with_static_release_status(controller, status);
            if let Some(error) = first_release_error {
                status.last_error = Some(error);
            }
            return status;
        }
        status.failed_processes = failures.status.count;
        status.last_error = failures.status.last_error;
        status
    }

    pub(crate) fn with_static_release_status(
        &self,
        controller: &MemoryPriorityController,
        mut status: MemoryPrioritySnapshot,
    ) -> MemoryPrioritySnapshot {
        let base = &self.static_base_failures;
        let mut pending_error = None;
        status.failed_processes = base.status.count;
        for (identity, error) in controller.static_release_failures() {
            if matches!(error, ProcessControlError::AccessDenied(_)) {
                continue;
            }
            status.failed_processes += 1;
            pending_error.get_or_insert_with(|| {
                format!("Restore {} ({}): {error}", identity.name, identity.id)
            });
        }
        status.last_error = if base.ordinary_release_first {
            base.status.last_error.clone().or(pending_error)
        } else {
            pending_error.or_else(|| base.status.last_error.clone())
        };
        if self.static_observed_targets {
            status.adjusted_processes =
                controller.policy_managed_process_count(ControlOwner::MemoryPriority);
        }
        status
    }

    pub(crate) fn record_restoration(
        action_log: &mut ActionLog,
        feature: ActionLogFeature,
        count: usize,
        reason: &str,
    ) {
        if count > 0 {
            action_log.record(
                feature,
                None,
                "",
                ActionLogResult::Restored,
                memory_priority_restore_summary_message(count, reason),
            );
        }
    }

    fn merge_release_summary(
        &mut self,
        summary: MemoryPriorityReleaseSummary,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
        reason: &str,
        failures: &mut MemoryPriorityFailures,
    ) {
        Self::record_restoration(
            action_log,
            action_log_feature,
            summary.restored_processes,
            reason,
        );
        for failure in summary.failures {
            record_process_mutation_failure(
                &mut self.failure_suppression,
                &failure.executable_path,
                &failure.error,
            );
            match failure.error {
                ProcessControlError::AccessDenied(message) => action_log.record(
                    action_log_feature,
                    Some(failure.process_id),
                    failure.process_name,
                    ActionLogResult::Skipped,
                    format!("{message} Previous Memory Priority could not be restored: {reason}."),
                ),
                error => {
                    let message = error.to_string();
                    let diagnostic = format!(
                        "Restore {} ({}): {message}",
                        failure.process_name, failure.process_id
                    );
                    let tracked = action_log_feature == ActionLogFeature::MemoryPriority
                        && failure.tracked_static;
                    if failures.first_release_error.is_none() {
                        failures.first_release_error = Some(diagnostic.clone());
                        failures.ordinary_release_first = !tracked;
                    }
                    if !tracked {
                        failures.status.count += 1;
                        failures.status.last_error.get_or_insert(diagnostic);
                    }
                    action_log.record(
                        action_log_feature,
                        Some(failure.process_id),
                        failure.process_name,
                        ActionLogResult::Failed,
                        message,
                    );
                }
            }
        }
    }

    fn is_executable_path_suppressed(
        &mut self,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = check_process_suppression(
            &mut self.failure_suppression,
            action_log_feature,
            "memory priority",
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

    #[cfg(test)]
    fn is_process_suppressed(
        &mut self,
        process_id: u32,
        process_name: &str,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        self.is_executable_path_suppressed(
            process_id,
            process_name,
            process_name,
            action_log_feature,
            action_log,
            auto_excluded_processes,
        )
    }

    #[cfg(test)]
    fn record_process_failure(&mut self, process_name: &str) {
        self.failure_suppression
            .record_process_failure(process_name);
    }

    fn clear_process_failure(&mut self, process_name: &str) {
        self.failure_suppression.clear_process_failure(process_name);
    }
}

#[derive(Default)]
struct MemoryPriorityFailures {
    status: PriorityFailures,
    first_release_error: Option<String>,
    ordinary_release_first: bool,
}

fn memory_priority_target_key(target: &MemoryPriorityTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
}

fn memory_priority_apply_summary_message(count: usize) -> String {
    format!(
        "Memory priority updated for {}.",
        process_count_label(count)
    )
}

fn memory_priority_restore_summary_message(count: usize, reason: &str) -> String {
    format!(
        "Restored previous memory priority for {}: {reason}.",
        process_count_label(count)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_process_failures_suppress_memory_priority_retries() {
        let mut manager = MemoryPriorityManager::default();
        let mut log = ActionLog::new(8);

        manager.record_process_failure(r"C:\Apps\app.exe");
        manager.record_process_failure(r"C:/Apps/app.exe");
        assert!(!manager.is_process_suppressed(
            42,
            r"C:\Apps\app.exe",
            ActionLogFeature::AdaptiveEngine,
            &mut log,
            &mut BTreeSet::new()
        ));

        manager.record_process_failure(r"C:\Apps\app.exe");
        assert!(manager.is_process_suppressed(
            42,
            r"C:\Apps\app.exe",
            ActionLogFeature::AdaptiveEngine,
            &mut log,
            &mut BTreeSet::new()
        ));
        assert!(manager.is_process_suppressed(
            43,
            r"C:/Apps/app.exe",
            ActionLogFeature::AdaptiveEngine,
            &mut log,
            &mut BTreeSet::new()
        ));

        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::AdaptiveEngine);
        assert_eq!(entries[0].result, ActionLogResult::Skipped);
        assert!(entries[0]
            .reason
            .contains("Stopped retrying memory priority"));
    }

    #[test]
    fn memory_priority_summary_messages_use_process_count() {
        assert_eq!(
            memory_priority_apply_summary_message(1),
            "Memory priority updated for 1 process."
        );
        assert_eq!(
            memory_priority_apply_summary_message(5),
            "Memory priority updated for 5 processes."
        );
        assert_eq!(
            memory_priority_restore_summary_message(1, "foreground app is unknown"),
            "Restored previous memory priority for 1 process: foreground app is unknown."
        );
    }

    #[test]
    fn unavailable_windows_report_a_failure_but_missing_focus_only_pauses() {
        let mut manager = MemoryPriorityManager::default();
        let mut controller = MemoryPriorityController::default();
        let mut log = ActionLog::default();
        let mut run = |detect_focus| {
            manager.update_rules(
                &mut controller,
                &MemoryPrioritySettings {
                    enabled: true,
                    foreground_detection_enabled: detect_focus,
                    visible_window_detection_enabled: true,
                    ..Default::default()
                },
                &ProcessGuardSettings::default(),
                true,
                true,
                None,
                &mut CycleObservations::with_processes(Vec::new())
                    .with_session_source(|| Some(1))
                    .with_visible_window_source(|| None),
                &mut log,
            )
        };
        let unavailable = run(false);
        assert!(unavailable.enabled && unavailable.observation_paused);
        assert_eq!(unavailable.failed_processes, 1);
        assert_eq!(
            unavailable.last_error.as_deref(),
            Some("Paused: visible windows are unavailable.")
        );
        let focus = run(true);
        assert!(focus.enabled && focus.observation_paused);
        assert_eq!(focus.failed_processes, 0);
        assert!(focus.last_error.is_none());
    }
}
