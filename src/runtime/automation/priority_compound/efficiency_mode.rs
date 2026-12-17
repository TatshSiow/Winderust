use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{EfficiencyModeSettings, ProcessGuardSettings},
    control::{
        priority_efficiency::{
            EfficiencyModeClaim, PriorityEfficiencyController, PriorityEfficiencyPlatform,
            PriorityEfficiencyReleaseSummary, ProcessPropertyApplyOutcome,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    rules::{ExecutionFailureTracker, ExecutionSuppression},
    runtime::observations::CycleObservations,
};

use super::super::priority_failures::{
    check_process_suppression, process_failure_message, PriorityFailures,
};
use super::process_priority::ProcessPriorityHandoff;
use crate::features::priority_control::{
    efficiency_mode::{ignore_timer_resolution_allowed, select, EfficiencyModeTarget},
    retain_active_paths, Selection,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EfficiencyModeSnapshot {
    pub enabled: bool,
    pub observation_paused: bool,
    pub waiting_for_power_source: bool,
    pub unsupported: bool,
    pub scanned_processes: usize,
    pub throttled_processes: usize,
    pub skipped_processes: usize,
    pub access_denied_processes: usize,
    pub failed_processes: usize,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct EfficiencyModeManager {
    failure_suppression: ExecutionFailureTracker,
    non_release_failures: EfficiencyModeFailures,
    release_error_reported: bool,
}

impl EfficiencyModeManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives shared observations and its state controller"
    )]
    pub(crate) fn update(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        settings: &EfficiencyModeSettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> EfficiencyModeSnapshot {
        self.update_with_process_priority(
            controller,
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
            action_log,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the shared policy pass can provide a fresh Process Priority plan"
    )]
    pub(crate) fn update_with_process_priority(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        settings: &EfficiencyModeSettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
    ) -> EfficiencyModeSnapshot {
        let (targets, scanned_processes) = match select(
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
        ) {
            Selection::Disabled(reason) => {
                // Switching off Efficiency Mode can leave Process Priority active on the same pass.
                let replacement = (automation_enabled && !settings.enabled)
                    .then_some((process_guard, allow_cross_session_process_control));
                return self.disabled_snapshot(
                    controller,
                    action_log,
                    process_priority,
                    replacement,
                    reason,
                );
            }
            Selection::Paused(reason, error) => {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    process_priority,
                    reason,
                    error,
                )
            }
            Selection::Ready {
                targets,
                scanned_processes,
            } => (targets, scanned_processes),
        };
        let active_targets = targets
            .iter()
            .map(efficiency_mode_target_key)
            .collect::<BTreeSet<_>>();
        retain_active_paths(
            &mut self.failure_suppression,
            targets.iter().map(|target| target.executable_path.as_str()),
        );

        let mut failures = EfficiencyModeFailures::default();
        let release = match process_priority {
            Some(handoff) => handoff.release_efficiency_mode(
                controller,
                &active_targets,
                Some((process_guard, allow_cross_session_process_control)),
            ),
            None => controller
                .release_efficiency_policy_except(ControlOwner::EfficiencyMode, &active_targets),
        };
        self.record_policy_release(
            release,
            action_log,
            "efficiency_mode.release_reason_no_longer_matches",
        );

        let mut skipped_processes = 0;
        let mut access_denied_processes = 0;
        for target in targets {
            if self
                .check_process_suppression(
                    target.process_id,
                    &target.process_name,
                    &target.executable_path,
                    action_log,
                )
                .suppressed
            {
                skipped_processes += 1;
                continue;
            }
            let control_target = ProcessControlTarget::automatic(
                target.process_id,
                target.process_name.clone(),
                PathBuf::from(&target.executable_path),
                target.creation_time,
            );
            let claim = EfficiencyModeClaim {
                target: control_target.with_process_guard(process_guard),
                owner: ControlOwner::EfficiencyMode,
                ignore_timer_resolution: ignore_timer_resolution_allowed(
                    target.process_id,
                    observations.active_audio_process_ids(),
                ),
            };
            match controller.apply_efficiency_claim(claim, allow_cross_session_process_control) {
                Ok(ProcessPropertyApplyOutcome::Applied) => {
                    self.clear_process_failure(&target.executable_path);
                    action_log.record(
                        ActionLogFeature::EfficiencyMode,
                        Some(target.process_id),
                        target.process_name,
                        ActionLogResult::Applied,
                        "EcoQoS enabled; process priority lowered.",
                    );
                }
                Ok(
                    ProcessPropertyApplyOutcome::Unchanged
                    | ProcessPropertyApplyOutcome::Preserved
                    | ProcessPropertyApplyOutcome::Shadowed,
                ) => self.clear_process_failure(&target.executable_path),
                Err(ProcessControlError::ProcessExited) => skipped_processes += 1,
                Err(ProcessControlError::AccessDenied(message)) => {
                    skipped_processes += 1;
                    access_denied_processes += 1;
                    self.failure_suppression
                        .suppress_process_failure(&target.executable_path);
                    action_log.record(
                        ActionLogFeature::EfficiencyMode,
                        Some(target.process_id),
                        target.process_name,
                        ActionLogResult::Skipped,
                        message,
                    );
                }
                Err(ProcessControlError::Unavailable(message)) => {
                    skipped_processes += 1;
                    failures.unsupported = true;
                    self.failure_suppression
                        .suppress_process_failure(&target.executable_path);
                    action_log.record(
                        ActionLogFeature::EfficiencyMode,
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
                        ActionLogFeature::EfficiencyMode,
                        "Apply",
                        target.process_id,
                        &target.process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }

        self.non_release_failures = failures;
        let status = EfficiencyModeSnapshot {
            enabled: true,
            scanned_processes,
            skipped_processes,
            access_denied_processes,
            ..Default::default()
        };
        self.with_release_status(controller, status)
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
    ) -> EfficiencyModeSnapshot {
        EfficiencyModeSnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unknown_power_source",
                None,
            )
        }
    }

    fn withdraw(
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
        replacement: Option<(&ProcessGuardSettings, bool)>,
    ) -> PriorityEfficiencyReleaseSummary {
        match process_priority {
            Some(handoff) => {
                handoff.release_efficiency_mode(controller, &BTreeSet::new(), replacement)
            }
            None => controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode),
        }
    }

    fn disabled_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
        replacement: Option<(&ProcessGuardSettings, bool)>,
        reason_key: &str,
    ) -> EfficiencyModeSnapshot {
        self.non_release_failures = EfficiencyModeFailures::default();
        self.record_policy_release(
            Self::withdraw(controller, process_priority, replacement),
            action_log,
            reason_key,
        );
        self.failure_suppression.clear();
        self.with_release_status(controller, EfficiencyModeSnapshot::default())
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
        reason_key: &str,
        observation_error: Option<String>,
    ) -> EfficiencyModeSnapshot {
        self.non_release_failures = EfficiencyModeFailures {
            status: PriorityFailures {
                last_error: observation_error,
                ..Default::default()
            },
            ..Default::default()
        };
        self.record_policy_release(
            Self::withdraw(controller, process_priority, None),
            action_log,
            reason_key,
        );
        let status = EfficiencyModeSnapshot {
            enabled: true,
            observation_paused: true,
            ..Default::default()
        };
        self.with_release_status(controller, status)
    }

    pub(crate) fn reported_release_is_resolved(
        &self,
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
    ) -> bool {
        self.release_error_reported
            && controller
                .efficiency_mode_release_failures()
                .next()
                .is_none()
    }

    pub(crate) fn with_release_status(
        &mut self,
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        mut status: EfficiencyModeSnapshot,
    ) -> EfficiencyModeSnapshot {
        status.throttled_processes =
            controller.policy_managed_process_count(ControlOwner::EfficiencyMode);
        status.failed_processes = self.non_release_failures.status.count;
        status.unsupported = self.non_release_failures.unsupported;
        let mut pending = controller.efficiency_mode_release_failures().peekable();
        self.release_error_reported = pending.peek().is_some();
        status.last_error = pending
            .peek()
            .map(|failure| {
                process_failure_message(
                    &format!("Restore {}", failure.property),
                    failure.process_id,
                    &failure.process_name,
                    &failure.error.to_string(),
                )
            })
            .or_else(|| self.non_release_failures.status.last_error.clone());
        for failure in pending {
            status.failed_processes += 1;
            status.unsupported |= matches!(failure.error, ProcessControlError::Unavailable(_));
        }
        status
    }

    pub(crate) fn finish_deferred_releases(
        &mut self,
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        status: EfficiencyModeSnapshot,
        summary: Option<PriorityEfficiencyReleaseSummary>,
        action_log: &mut ActionLog,
    ) -> EfficiencyModeSnapshot {
        let Some(summary) = summary else {
            return status;
        };
        if status.enabled {
            self.record_policy_release(
                summary,
                action_log,
                "efficiency_mode.release_reason_no_longer_matches",
            );
        } else {
            Self::record_release_summary(
                summary,
                action_log,
                "efficiency_mode.release_reason_feature_disabled",
            );
        }
        self.with_release_status(controller, status)
    }

    fn record_policy_release(
        &mut self,
        summary: PriorityEfficiencyReleaseSummary,
        action_log: &mut ActionLog,
        reason_key: &str,
    ) {
        for failure in &summary.failures {
            record_process_mutation_failure(
                &mut self.failure_suppression,
                &failure.executable_path,
                &failure.error,
            );
        }
        Self::record_release_summary(summary, action_log, reason_key);
    }

    pub(crate) fn record_release_summary(
        summary: PriorityEfficiencyReleaseSummary,
        action_log: &mut ActionLog,
        reason_key: &str,
    ) {
        if summary.restored_processes > 0 {
            let locale = rust_i18n::locale();
            action_log.record(
                ActionLogFeature::EfficiencyMode,
                None,
                "",
                ActionLogResult::Restored,
                rust_i18n::t!(
                    "efficiency_mode.log_restored",
                    locale = &*locale,
                    count = summary.restored_processes,
                    reason = rust_i18n::t!(reason_key, locale = &*locale)
                ),
            );
        }
        for failure in summary.failures {
            let reason = if failure.error.is_mutation_recovery_blocked() {
                failure.error.to_string()
            } else {
                format!("Restore {} failed. {}", failure.property, failure.error)
            };
            action_log.record(
                ActionLogFeature::EfficiencyMode,
                Some(failure.process_id),
                failure.process_name,
                ActionLogResult::Failed,
                reason,
            );
        }
    }

    fn check_process_suppression(
        &mut self,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
    ) -> ExecutionSuppression {
        check_process_suppression(
            &mut self.failure_suppression,
            ActionLogFeature::EfficiencyMode,
            "Efficiency Mode",
            process_id,
            process_name,
            executable_path,
            action_log,
        )
    }

    #[cfg(test)]
    fn is_process_suppressed(
        &mut self,
        process_id: u32,
        process_name: &str,
        action_log: &mut ActionLog,
    ) -> bool {
        self.check_process_suppression(process_id, process_name, process_name, action_log)
            .suppressed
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
struct EfficiencyModeFailures {
    unsupported: bool,
    status: PriorityFailures,
}

fn efficiency_mode_target_key(target: &EfficiencyModeTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
}

#[cfg(test)]
mod tests;
