use crate::runtime::observations::ExecutableObservations;
use std::{collections::BTreeSet, time::Instant};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{DynamicPriorityBoostSettings, ProcessGuardSettings},
    control::{
        dynamic_priority_boost::{
            DynamicPriorityBoostApplyOutcome, DynamicPriorityBoostClaim,
            DynamicPriorityBoostController, DynamicPriorityBoostReleaseSummary,
            DynamicPriorityBoostState,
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
pub struct DynamicPriorityBoostSnapshot {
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
pub struct DynamicPriorityBoostManager {
    failure_suppression: ExecutionFailureTracker,
    non_release_failures: PriorityFailures,
    checked: PriorityCheckCache<DynamicPriorityBoostState>,
}

impl DynamicPriorityBoostManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local controller and observations are clearer here than an argument bundle"
    )]
    pub fn update(
        &mut self,
        controller: &mut DynamicPriorityBoostController,
        settings: &DynamicPriorityBoostSettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> DynamicPriorityBoostSnapshot {
        self.non_release_failures = PriorityFailures::default();
        if !automation_enabled {
            let failures = self.clear_all(controller, action_log, "automation disabled");
            self.failure_suppression.clear();
            return DynamicPriorityBoostSnapshot {
                enabled: false,
                failed_processes: failures.count,
                last_error: failures.last_error,
                ..Default::default()
            };
        }

        if !settings.enabled {
            let failures = self.clear_all(
                controller,
                action_log,
                "dynamic priority boost defaults disabled",
            );
            self.failure_suppression.clear();
            return DynamicPriorityBoostSnapshot {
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
                foreground_differs: settings.foreground_boost != settings.background_boost,
                child_protection: settings.child_protection,
            },
        ) {
            Ok(scan) => scan,
            Err(pause) => {
                self.non_release_failures.last_error = pause.error;
                return self.paused_snapshot(controller, action_log, pause.reason);
            }
        };

        let mut previous = self.checked.take_previous(
            observations.reuse_priority_checks() && !controller.has_unconfirmed_policy_state(),
        );
        let Some(targets) = scan.select(
            observations,
            &previous,
            &self.failure_suppression,
            |path, tier, allow_default| boost_policy(settings, path, tier, allow_default),
            |_| false,
        ) else {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown");
        };

        let plan = targets.prepare(
            &mut self.failure_suppression,
            ActionLogFeature::DynamicPriorityBoost,
            "Dynamic Priority Boost",
            action_log,
        );
        let release_failures = self.release_non_targets(
            controller,
            &plan.active,
            action_log,
            "process is excluded or no longer matches dynamic priority boost defaults",
        );
        let cache_results = plan.observations_complete
            && release_failures.count == 0
            && controller.release_retry_delay(Instant::now()).is_none()
            && !controller.has_unconfirmed_policy_state();
        if !cache_results {
            previous.clear();
        }
        let mut skipped_processes = plan.skipped_processes;
        let mut applied_processes = 0;
        for target in plan.pending {
            if self
                .checked
                .reuse(&mut previous, &target, &self.failure_suppression)
                .is_some()
            {
                observations.note_priority_check_reused();
                continue;
            }
            let process_id = target.process.id;
            let process_name = target.process.name.as_str();
            let executable_path = target.path.as_ref();
            let claim = DynamicPriorityBoostClaim {
                target: target.control_target(process_guard),
                owner: ControlOwner::DynamicPriorityBoost,
                state: target.policy,
            };
            let result = controller.apply_policy_claim(claim, allow_cross_session_process_control);
            if cache_results && result.is_ok() {
                self.checked.record_verified(&target, false);
            }
            match result {
                Ok(DynamicPriorityBoostApplyOutcome::Applied) => {
                    applied_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Ok(DynamicPriorityBoostApplyOutcome::Unchanged) => {
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                }
                Err(ProcessControlError::AccessDenied(message)) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .suppress_process_failure(executable_path);
                    action_log.record(
                        ActionLogFeature::DynamicPriorityBoost,
                        Some(process_id),
                        process_name,
                        ActionLogResult::Skipped,
                        message,
                    );
                }
                Err(err) => {
                    if !previous.is_empty()
                        && (matches!(err, ProcessControlError::Recovery(_))
                            || controller.has_unconfirmed_policy_state())
                    {
                        previous.clear();
                    }
                    record_process_mutation_failure(
                        &mut self.failure_suppression,
                        executable_path,
                        &err,
                    );
                    self.non_release_failures.record(
                        ActionLogFeature::DynamicPriorityBoost,
                        "Apply",
                        process_id,
                        process_name,
                        err,
                        Some(action_log),
                    );
                }
            }
        }
        if controller.has_unconfirmed_policy_state() {
            self.checked.clear();
        }
        if applied_processes > 0 {
            action_log.record(
                ActionLogFeature::DynamicPriorityBoost,
                None,
                "",
                ActionLogResult::Applied,
                format!(
                    "Priority boost updated for {}.",
                    process_count_label(applied_processes)
                ),
            );
        }

        DynamicPriorityBoostSnapshot {
            enabled: true,
            scanned_processes: plan.scanned_processes,
            adjusted_processes: controller.policy_managed_process_count(),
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
        controller: &mut DynamicPriorityBoostController,
        action_log: &mut ActionLog,
    ) -> DynamicPriorityBoostSnapshot {
        self.non_release_failures = PriorityFailures::default();
        DynamicPriorityBoostSnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, "power source is unknown")
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut DynamicPriorityBoostController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> DynamicPriorityBoostSnapshot {
        let failures = self.clear_all(controller, action_log, reason);
        DynamicPriorityBoostSnapshot {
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
        controller: &mut DynamicPriorityBoostController,
        active_targets: &BTreeSet<ProcessTargetKey>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        let summary = controller.release_policy_except(active_targets);
        self.record_policy_release(summary, action_log, reason)
    }

    fn clear_all(
        &mut self,
        controller: &mut DynamicPriorityBoostController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        self.checked.clear();
        let summary = controller.release_all_policy();
        self.record_policy_release(summary, action_log, reason)
    }

    pub(crate) fn report_release_retry(
        &self,
        controller: &DynamicPriorityBoostController,
        summary: DynamicPriorityBoostReleaseSummary,
        mut status: DynamicPriorityBoostSnapshot,
        action_log: &mut ActionLog,
    ) -> DynamicPriorityBoostSnapshot {
        let failures =
            Self::record_release_summary(summary, action_log, "restoration retry completed", false);
        status.auto_excluded_processes.clear();
        status.failed_processes = self.non_release_failures.count + failures.count;
        status.last_error = failures
            .last_error
            .or_else(|| self.non_release_failures.last_error.clone());
        if status.enabled {
            status.adjusted_processes = controller.policy_managed_process_count();
        }
        status
    }

    fn record_policy_release(
        &mut self,
        summary: DynamicPriorityBoostReleaseSummary,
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
        summary: DynamicPriorityBoostReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
        log_failures: bool,
    ) -> PriorityFailures {
        let mut failures = PriorityFailures::default();
        for failure in summary.failures {
            failures.record(
                ActionLogFeature::DynamicPriorityBoost,
                "Restore",
                failure.process_id,
                &failure.process_name,
                failure.error,
                log_failures.then_some(&mut *action_log),
            );
        }
        if summary.restored_processes > 0 {
            action_log.record(
                ActionLogFeature::DynamicPriorityBoost,
                None,
                "",
                ActionLogResult::Restored,
                format!(
                    "Restored dynamic priority boost for {}: {reason}.",
                    process_count_label(summary.restored_processes)
                ),
            );
        }
        failures
    }
}

fn boost_policy(
    settings: &DynamicPriorityBoostSettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<DynamicPriorityBoostState> {
    settings
        .override_for(
            path,
            tier == PriorityProcessTier::Foreground,
            tier == PriorityProcessTier::VisibleWindow,
            &ExecutableObservations,
        )
        .unwrap_or_else(|| {
            allow_default.then(|| {
                tier.select(
                    settings.foreground_boost,
                    settings.visible_window_boost,
                    settings.background_boost,
                )
            })
        })?
        .disabled_flag()
        .map(DynamicPriorityBoostState::from_disabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::ProcessDynamicPriorityBoostSetting, foreground::ProcessInfo};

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
        let mut manager = DynamicPriorityBoostManager::default();
        let mut controller = DynamicPriorityBoostController::default();
        let mut action_log = ActionLog::default();
        let mut settings = DynamicPriorityBoostSettings {
            enabled: true,
            foreground_boost: ProcessDynamicPriorityBoostSetting::Disabled,
            background_boost: ProcessDynamicPriorityBoostSetting::Default,
            ..Default::default()
        };
        let mut update = |settings: &DynamicPriorityBoostSettings| {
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
        settings.foreground_boost = ProcessDynamicPriorityBoostSetting::Default;
        settings.child_protection.focused_app_children = false;
        let uniform = update(&settings);
        assert!(!uniform.observation_paused);
        assert_eq!(uniform.scanned_processes, 1);
    }

    #[test]
    fn repeated_failures_emit_one_boost_auto_exclusion_and_success_resets_it() {
        let mut manager = DynamicPriorityBoostManager::default();
        let mut log = ActionLog::new(8);
        let path = r"C:\Apps\app.exe";
        let mut observations = super::super::reconciliation::tests::sibling_processes();
        let settings = DynamicPriorityBoostSettings {
            enabled: true,
            foreground_detection_enabled: false,
            visible_window_detection_enabled: false,
            background_boost: ProcessDynamicPriorityBoostSetting::Disabled,
            ..Default::default()
        };
        let mut controller = DynamicPriorityBoostController::default();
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
        assert_eq!(
            log.entries()[0].feature,
            ActionLogFeature::DynamicPriorityBoost
        );
        manager.failure_suppression.clear_process_failure(path);
        assert!(
            !manager
                .failure_suppression
                .process_suppression(path)
                .suppressed
        );
    }
}
