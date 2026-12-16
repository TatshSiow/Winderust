use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{GpuPrioritySettings, ProcessGpuPriority, ProcessGuardSettings},
    control::{
        gpu_priority::{
            GpuPriorityApplyOutcome, GpuPriorityClaim, GpuPriorityController, GpuPriorityPlatform,
            GpuPriorityPreservation, GpuPriorityReleaseSummary,
        },
        process::{ControlOwner, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    foreground::process_count_label,
    process_values::ProcessControlError,
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::{
    failures::PriorityFailures,
    reconciliation::{PriorityCheckCache, PriorityDetection, PriorityScan},
    PriorityProcessTier,
};

mod restrictions;
mod skip_log;

const GPU_PRIORITY_SUMMARY_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Process ID and creation time distinguish simultaneous instances and reused IDs.
type ProcessInstance = (u32, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuPrioritySkip {
    Unavailable,
    AccessDenied,
    Win32kRestricted,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuPrioritySnapshot {
    pub enabled: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub denied_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct GpuPriorityManager {
    failure_suppression: ExecutionFailureTracker,
    non_release_failures: PriorityFailures,
    checked: PriorityCheckCache<(ProcessGpuPriority, GpuPriorityPreservation)>,
    restrictions: restrictions::RestrictedProcesses,
    pending_skips: BTreeMap<ProcessInstance, GpuPrioritySkip>,
    pending_apply_log_count: usize,
    warning_log: skip_log::SkipWindow,
    restriction_log: skip_log::SkipWindow,
    last_apply_summary_logged_at: Option<Instant>,
}

impl GpuPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local controller and observations are clearer here than an argument bundle"
    )]
    pub fn update(
        &mut self,
        controller: &mut GpuPriorityController<impl GpuPriorityPlatform>,
        settings: &GpuPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> GpuPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        if !automation_enabled || !settings.enabled {
            let reason = if automation_enabled {
                "GPU priority defaults disabled"
            } else {
                "automation disabled"
            };
            let failures = self.clear_all(controller, action_log, reason);
            self.failure_suppression.clear();
            self.restrictions = Default::default();
            self.pending_skips.clear();
            self.warning_log = Default::default();
            self.restriction_log = Default::default();
            return GpuPrioritySnapshot {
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
                return self.paused_snapshot(controller, action_log, pause.reason, pause.error);
            }
        };
        self.restrictions
            .begin_scan(controller.managed_process_ids());
        let mut previous = self.checked.take_previous(
            observations.reuse_priority_checks() && !controller.has_unconfirmed_policy_state(),
        );
        let Some(targets) = scan.select(
            observations,
            &previous,
            &self.failure_suppression,
            |path, tier, allow_default| priority_policy(settings, path, tier, allow_default),
            |process| self.restrictions.observe(process.id, process.creation_time),
        ) else {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown", None);
        };
        self.restrictions.finish_scan();
        self.pending_skips
            .retain(|&(id, created), _| targets.contains_instance(id, created));
        let plan = targets.prepare(
            &mut self.failure_suppression,
            ActionLogFeature::GpuPriority,
            "GPU Priority",
            action_log,
        );
        let release_failures = self.release_non_targets(
            controller,
            &plan.active,
            action_log,
            "process is excluded or no longer matches GPU priority defaults",
        );
        let cache_results = plan.observations_complete
            && release_failures.count == 0
            && controller.release_retry_delay(Instant::now()).is_none()
            && !controller.has_unconfirmed_policy_state();
        if !cache_results {
            previous.clear();
        }
        let mut skipped_processes = plan.skipped_processes;
        let mut denied_processes = 0;
        let mut applied_log_count = 0;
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
            let claim = GpuPriorityClaim {
                target: target.control_target(process_guard),
                owner: ControlOwner::GpuPriority,
                priority: target.policy.0,
                preservation: target.policy.1,
            };
            let instance = (process_id, target.creation_time);
            let result = controller.apply_policy_claim(claim, allow_cross_session_process_control);
            self.observe_skip_result(instance, executable_path, &result, action_log);
            if cache_results
                && matches!(
                    result,
                    Ok(GpuPriorityApplyOutcome::Applied
                        | GpuPriorityApplyOutcome::Unchanged
                        | GpuPriorityApplyOutcome::Preserved)
                )
            {
                self.checked
                    .record_verified(&target, result == Ok(GpuPriorityApplyOutcome::Preserved));
            }
            match result {
                Ok(GpuPriorityApplyOutcome::Win32kRestricted(_)) => {
                    self.restrictions.remember(instance);
                    skipped_processes += 1;
                }
                Ok(GpuPriorityApplyOutcome::Applied) => {
                    applied_log_count += 1;
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Ok(GpuPriorityApplyOutcome::Unchanged) => {
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Ok(GpuPriorityApplyOutcome::Preserved) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(executable_path);
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                }
                Err(ProcessControlError::AccessDenied(_)) => {
                    skipped_processes += 1;
                    denied_processes += 1;
                }
                Err(
                    ProcessControlError::Unavailable(_)
                    | ProcessControlError::IdentityUnavailable(_),
                ) => {
                    skipped_processes += 1;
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
                        ActionLogFeature::GpuPriority,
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
            self.checked.clear();
        }
        self.record_pending_log_summaries(applied_log_count, Instant::now(), action_log);

        let failures = self.with_non_release_failures(release_failures);
        GpuPrioritySnapshot {
            enabled: true,
            scanned_processes: plan.scanned_processes,
            adjusted_processes: controller.policy_managed_process_count(),
            skipped_processes,
            denied_processes,
            failed_processes: failures.count,
            auto_excluded_processes: plan.auto_excluded_processes,
            observation_paused: false,
            waiting_for_power_source: false,
            last_error: failures.last_error,
        }
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut GpuPriorityController,
        action_log: &mut ActionLog,
    ) -> GpuPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        GpuPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, "power source is unknown", None)
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut GpuPriorityController<impl GpuPriorityPlatform>,
        action_log: &mut ActionLog,
        reason: &str,
        observation_error: Option<String>,
    ) -> GpuPrioritySnapshot {
        let failures = self.clear_all(controller, action_log, reason);
        // A temporary pause must not start a new skip summary window.
        self.record_pending_log_summaries(0, Instant::now(), action_log);
        self.non_release_failures.last_error = observation_error;
        let failures = self.with_non_release_failures(failures);
        GpuPrioritySnapshot {
            enabled: true,
            observation_paused: true,
            failed_processes: failures.count,
            last_error: failures.last_error,
            ..Default::default()
        }
    }

    pub(crate) fn report_release_retry(
        &mut self,
        controller: &GpuPriorityController,
        summary: GpuPriorityReleaseSummary,
        mut status: GpuPrioritySnapshot,
        action_log: &mut ActionLog,
    ) -> GpuPrioritySnapshot {
        let failures =
            self.record_release_summary(summary, action_log, "restoration retry completed", false);
        let failures = self.with_non_release_failures(failures);
        status.auto_excluded_processes.clear();
        status.failed_processes = failures.count;
        status.last_error = failures.last_error;
        if status.enabled && !status.observation_paused {
            status.adjusted_processes = controller.policy_managed_process_count();
        }
        status
    }

    fn with_non_release_failures(&self, release: PriorityFailures) -> PriorityFailures {
        PriorityFailures {
            count: release.count + self.non_release_failures.count,
            last_error: release
                .last_error
                .or_else(|| self.non_release_failures.last_error.clone()),
        }
    }

    fn release_non_targets(
        &mut self,
        controller: &mut GpuPriorityController<impl GpuPriorityPlatform>,
        active_targets: &BTreeSet<ProcessTargetKey>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        let summary = controller.release_policy_except(active_targets);
        self.record_release_summary(summary, action_log, reason, true)
    }

    fn clear_all(
        &mut self,
        controller: &mut GpuPriorityController<impl GpuPriorityPlatform>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        self.checked.clear();
        let summary = controller.release_all_policy();
        let failures = self.record_release_summary(summary, action_log, reason, true);
        self.pending_apply_log_count = 0;
        self.last_apply_summary_logged_at = None;
        failures
    }

    fn record_release_summary(
        &mut self,
        summary: GpuPriorityReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
        report_failures: bool,
    ) -> PriorityFailures {
        let mut failures = PriorityFailures::default();
        for failure in summary.failures {
            if failure.error == ProcessControlError::ProcessExited {
                continue;
            }
            if let (true, Some(executable_path)) =
                (report_failures, failure.executable_path.to_str())
            {
                record_process_mutation_failure(
                    &mut self.failure_suppression,
                    executable_path,
                    &failure.error,
                );
            }
            if let ProcessControlError::AccessDenied(cause)
            | ProcessControlError::Unavailable(cause)
            | ProcessControlError::IdentityUnavailable(cause) = &failure.error
            {
                if report_failures {
                    action_log.record(
                        ActionLogFeature::GpuPriority,
                        Some(failure.process_id),
                        failure.process_name,
                        ActionLogResult::Skipped,
                        format!("Skipped GPU priority restoration ({reason}). {cause}"),
                    );
                }
            } else {
                failures.record(
                    ActionLogFeature::GpuPriority,
                    "Restore",
                    failure.process_id,
                    &failure.process_name,
                    failure.error,
                    report_failures.then_some(&mut *action_log),
                );
            }
        }
        if summary.restored_processes > 0 {
            action_log.record(
                ActionLogFeature::GpuPriority,
                None,
                "",
                ActionLogResult::Restored,
                format!(
                    "Restored previous GPU priority for {}: {reason}.",
                    process_count_label(summary.restored_processes)
                ),
            );
        }
        failures
    }

    fn record_pending_log_summaries(
        &mut self,
        applied_count: usize,
        now: Instant,
        action_log: &mut ActionLog,
    ) {
        self.pending_apply_log_count += applied_count;

        if self.pending_apply_log_count > 0
            && gpu_priority_summary_log_due(self.last_apply_summary_logged_at, now)
        {
            let count = std::mem::take(&mut self.pending_apply_log_count);
            self.last_apply_summary_logged_at = Some(now);
            action_log.record(
                ActionLogFeature::GpuPriority,
                None,
                "",
                ActionLogResult::Applied,
                gpu_priority_apply_summary_message(count),
            );
        }

        self.record_pending_skip_summary(now, action_log);
    }
}

fn gpu_priority_apply_summary_message(count: usize) -> String {
    format!("GPU priority updated for {}.", process_count_label(count))
}

fn gpu_priority_summary_log_due(last_logged_at: Option<Instant>, now: Instant) -> bool {
    last_logged_at.is_none_or(|last| now.duration_since(last) >= GPU_PRIORITY_SUMMARY_LOG_INTERVAL)
}

fn priority_policy(
    settings: &GpuPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessGpuPriority, GpuPriorityPreservation)> {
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
    settings: &GpuPrioritySettings,
    tier: PriorityProcessTier,
) -> GpuPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            GpuPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            GpuPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            GpuPriorityPreservation::PreserveLower
        }
        _ => GpuPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests;
