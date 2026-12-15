use crate::runtime::observations::ExecutableObservations;
use std::{collections::BTreeSet, time::Instant};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{IoPrioritySettings, ProcessGuardSettings, ProcessIoPriority},
    control::{
        io_priority::{
            IoPriorityApplyOutcome, IoPriorityClaim, IoPriorityController, IoPriorityPreservation,
            IoPriorityReleaseSummary,
        },
        process::{ControlOwner, ProcessControlError, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    foreground::process_count_label,
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::{
    failures::PriorityFailures,
    reconciliation::{PriorityCheckCache, PriorityDetection, PriorityScan},
    PriorityProcessTier,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IoPrioritySnapshot {
    pub enabled: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct IoPriorityManager {
    failure_suppression: ExecutionFailureTracker,
    non_release_failures: PriorityFailures,
    checked: PriorityCheckCache<(ProcessIoPriority, IoPriorityPreservation)>,
}

impl IoPriorityManager {
    pub(crate) fn invalidate_priority_checks(&mut self) {
        self.checked.clear();
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local controller and observations are clearer here than an argument bundle"
    )]
    pub fn update(
        &mut self,
        controller: &mut IoPriorityController,
        settings: &IoPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> IoPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        if !automation_enabled {
            let failures = self.clear_all(controller, action_log, "automation disabled");
            self.failure_suppression.clear();
            return IoPrioritySnapshot {
                enabled: false,
                failed_processes: failures.count,
                last_error: failures.last_error,
                ..Default::default()
            };
        }

        if !settings.enabled {
            let failures = self.clear_all(controller, action_log, "I/O priority defaults disabled");
            self.failure_suppression.clear();
            return IoPrioritySnapshot {
                enabled: false,
                failed_processes: failures.count,
                last_error: failures.last_error,
                ..Default::default()
            };
        }

        let scan = match PriorityScan::capture(
            observations,
            process_guard,
            allow_cross_session_process_control,
            foreground_process_id,
            PriorityDetection {
                foreground: settings.foreground_detection_enabled,
                visible_window: settings.visible_window_detection_enabled,
                foreground_differs: settings.foreground_priority != settings.background_priority,
                child_protection: settings.child_protection,
            },
        ) {
            Ok(scan) => scan,
            Err(pause) => {
                self.non_release_failures.last_error = pause.error;
                return self.paused_snapshot(controller, action_log, pause.reason);
            }
        };

        // Adaptive Engine can acquire or release this property outside the static pass.
        let adaptive_idle = !controller.has_adaptive_restraint_state();
        let mut previous = self.checked.take_previous(
            observations.reuse_priority_checks()
                && adaptive_idle
                && !controller.has_unconfirmed_policy_state(),
        );
        let Some(targets) = scan.select(
            observations,
            &previous,
            &self.failure_suppression,
            |path, tier, allow_default| priority_policy(settings, path, tier, allow_default),
            |_| false,
        ) else {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown");
        };

        let plan = targets.prepare(
            &mut self.failure_suppression,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            action_log,
        );
        let release_failures = self.release_non_targets(
            controller,
            &plan.active,
            action_log,
            "process is excluded or no longer matches I/O priority defaults",
        );
        let cache_results = adaptive_idle
            && plan.observations_complete
            && release_failures.count == 0
            && controller.release_retry_delay(Instant::now()).is_none()
            && !controller.has_unconfirmed_policy_state();
        if !cache_results {
            previous.clear();
        }
        let mut skipped_processes = plan.skipped_processes;
        let mut applied_processes = 0;
        for target in plan.pending {
            if let Some(preserved) =
                self.checked
                    .reuse(&mut previous, &target, &self.failure_suppression)
            {
                skipped_processes += usize::from(preserved);
                observations.note_priority_check_reused();
                continue;
            }
            let process_id = target.process.id;
            let process_name = target.process.name.as_str();
            let executable_path = target.path.as_ref();
            let claim = IoPriorityClaim {
                target: target.control_target(process_guard),
                owner: ControlOwner::IoPriority,
                priority: target.policy.0,
                preservation: target.policy.1,
            };
            let result = controller.apply_policy_claim(claim, allow_cross_session_process_control);
            if cache_results
                && matches!(
                    result,
                    Ok(IoPriorityApplyOutcome::Applied
                        | IoPriorityApplyOutcome::Unchanged
                        | IoPriorityApplyOutcome::Preserved)
                )
            {
                self.checked
                    .record_verified(&target, result == Ok(IoPriorityApplyOutcome::Preserved));
            }
            match result {
                Ok(IoPriorityApplyOutcome::Applied) => {
                    applied_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Ok(IoPriorityApplyOutcome::Unchanged) => {
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Ok(IoPriorityApplyOutcome::Preserved | IoPriorityApplyOutcome::Shadowed) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Err(ProcessControlError::ProcessExited) => skipped_processes += 1,
                Err(ProcessControlError::AccessDenied(message)) => {
                    skipped_processes += 1;
                    if self
                        .failure_suppression
                        .suppress_process_failure(executable_path)
                    {
                        action_log.record(
                            ActionLogFeature::IoPriority,
                            Some(process_id),
                            process_name,
                            ActionLogResult::Skipped,
                            message,
                        );
                    }
                }
                Err(error) => {
                    if !previous.is_empty()
                        && (matches!(error, ProcessControlError::Recovery(_))
                            || controller.has_unconfirmed_policy_state())
                    {
                        previous.clear();
                    }
                    record_process_mutation_failure(
                        &mut self.failure_suppression,
                        executable_path,
                        &error,
                    );
                    self.non_release_failures.record(
                        ActionLogFeature::IoPriority,
                        "Apply",
                        process_id,
                        process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }
        if controller.has_unconfirmed_policy_state() {
            self.invalidate_priority_checks();
        }
        if applied_processes > 0 {
            action_log.record(
                ActionLogFeature::IoPriority,
                None,
                "",
                ActionLogResult::Applied,
                format!(
                    "I/O priority updated for {}.",
                    process_count_label(applied_processes)
                ),
            );
        }

        IoPrioritySnapshot {
            enabled: true,
            scanned_processes: plan.scanned_processes,
            adjusted_processes: controller.policy_managed_process_count(ControlOwner::IoPriority),
            skipped_processes,
            failed_processes: release_failures.count + self.non_release_failures.count,
            auto_excluded_processes: plan.auto_excluded_processes,
            observation_paused: false,
            waiting_for_power_source: false,
            last_error: release_failures
                .last_error
                .or_else(|| self.non_release_failures.last_error.clone()),
        }
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut IoPriorityController,
        action_log: &mut ActionLog,
    ) -> IoPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        IoPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, "power source is unknown")
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut IoPriorityController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> IoPrioritySnapshot {
        let failures = self.clear_all(controller, action_log, reason);
        IoPrioritySnapshot {
            enabled: true,
            observation_paused: true,
            failed_processes: failures.count,
            last_error: failures
                .last_error
                .or_else(|| self.non_release_failures.last_error.clone()),
            ..Default::default()
        }
    }

    fn release_non_targets(
        &mut self,
        controller: &mut IoPriorityController,
        active_targets: &BTreeSet<ProcessTargetKey>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        let summary = controller.release_policy_except(ControlOwner::IoPriority, active_targets);
        self.record_policy_release(summary, action_log, reason)
    }

    fn clear_all(
        &mut self,
        controller: &mut IoPriorityController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        self.invalidate_priority_checks();
        let summary = controller.release_all_policy(ControlOwner::IoPriority);
        self.record_policy_release(summary, action_log, reason)
    }

    pub(crate) fn report_release_retry(
        &self,
        controller: &IoPriorityController,
        summary: IoPriorityReleaseSummary,
        mut status: IoPrioritySnapshot,
        action_log: &mut ActionLog,
    ) -> IoPrioritySnapshot {
        let failures =
            Self::record_release_summary(summary, action_log, "restoration retry completed", false);
        status.auto_excluded_processes.clear();
        status.failed_processes = self.non_release_failures.count + failures.count;
        status.last_error = failures
            .last_error
            .or_else(|| self.non_release_failures.last_error.clone());
        if status.enabled {
            status.adjusted_processes =
                controller.policy_managed_process_count(ControlOwner::IoPriority);
        }
        status
    }

    fn record_policy_release(
        &mut self,
        summary: IoPriorityReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        for failure in &summary.failures {
            if let Some(executable_path) = failure.executable_path.to_str() {
                record_process_mutation_failure(
                    &mut self.failure_suppression,
                    executable_path,
                    &failure.error,
                );
            }
        }
        Self::record_release_summary(summary, action_log, reason, true)
    }

    fn record_release_summary(
        summary: IoPriorityReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
        log_failures: bool,
    ) -> PriorityFailures {
        let mut failures = PriorityFailures::default();
        for failure in summary.failures {
            failures.record(
                ActionLogFeature::IoPriority,
                "Restore",
                failure.process_id,
                &failure.process_name,
                failure.error,
                log_failures.then_some(&mut *action_log),
            );
        }
        if summary.restored_processes > 0 {
            action_log.record(
                ActionLogFeature::IoPriority,
                None,
                "",
                ActionLogResult::Restored,
                format!(
                    "Restored previous I/O priority for {}: {reason}.",
                    process_count_label(summary.restored_processes)
                ),
            );
        }
        failures
    }
}

fn priority_policy(
    settings: &IoPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessIoPriority, IoPriorityPreservation)> {
    let priority = settings
        .override_for(
            path,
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
        })?
        .priority()?;
    Some((priority, tier_preservation(settings, tier)))
}

fn tier_preservation(
    settings: &IoPrioritySettings,
    tier: PriorityProcessTier,
) -> IoPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            IoPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            IoPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            IoPriorityPreservation::PreserveLower
        }
        _ => IoPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::ProcessIoPrioritySetting, foreground::ProcessInfo};

    #[test]
    fn unverified_foreground_pauses_when_policy_depends_on_focus() {
        let process_id = std::process::id();
        let mut observations = CycleObservations::with_processes(vec![ProcessInfo {
            id: process_id,
            creation_time: Some(0),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name: "test process".to_owned(),
            image_path: None,
        }]);
        let mut manager = IoPriorityManager::default();
        let mut controller = IoPriorityController::default();
        let mut action_log = ActionLog::default();
        let mut settings = IoPrioritySettings {
            enabled: true,
            foreground_priority: ProcessIoPrioritySetting::Low,
            background_priority: ProcessIoPrioritySetting::Default,
            ..Default::default()
        };
        let mut update = |settings: &IoPrioritySettings| {
            manager.update(
                &mut controller,
                settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                Some(process_id),
                &mut observations,
                &mut action_log,
            )
        };

        assert!(update(&settings).observation_paused);
        settings.foreground_detection_enabled = false;
        assert!(!update(&settings).observation_paused);

        settings.foreground_detection_enabled = true;
        settings.foreground_priority = ProcessIoPrioritySetting::Default;
        settings.child_protection.focused_app_children = false;
        let uniform = update(&settings);
        assert!(!uniform.observation_paused);
        assert_eq!(uniform.scanned_processes, 1);
    }

    #[test]
    fn repeated_failures_emit_one_io_auto_exclusion_and_success_resets_it() {
        let mut manager = IoPriorityManager::default();
        let mut log = ActionLog::new(8);
        let path = r"C:\Apps\app.exe";
        let mut observations = super::super::reconciliation::tests::sibling_processes();
        let settings = IoPrioritySettings {
            enabled: true,
            foreground_detection_enabled: false,
            visible_window_detection_enabled: false,
            background_priority: ProcessIoPrioritySetting::Low,
            ..Default::default()
        };
        let mut controller = IoPriorityController::default();
        manager.failure_suppression.record_process_failure(path);
        manager
            .failure_suppression
            .record_process_failure(r"C:/Apps/app.exe");
        assert!(
            !manager
                .failure_suppression
                .process_suppression(path)
                .suppressed
        );
        manager.failure_suppression.record_process_failure(path);
        for expected in [vec![path.to_owned()], Vec::new()] {
            let status = manager.update(
                &mut controller,
                &settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                None,
                &mut observations,
                &mut log,
            );
            assert_eq!(status.skipped_processes, 2);
            assert_eq!(status.auto_excluded_processes, expected);
            assert_eq!(status.failed_processes, 0);
            assert_eq!(status.adjusted_processes, 0);
        }
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].feature, ActionLogFeature::IoPriority);
        manager.failure_suppression.clear_process_failure(path);
        assert!(
            !manager
                .failure_suppression
                .process_suppression(path)
                .suppressed
        );
    }

    #[test]
    fn focus_visible_and_background_preservation_directions_are_explicit() {
        let mut settings = IoPrioritySettings::default();
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Foreground),
            IoPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            IoPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Background),
            IoPriorityPreservation::PreserveLower
        );
        settings.preserve_visible_window_priority = false;
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            IoPriorityPreservation::Exact
        );
    }
}
