use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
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
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    foreground::{
        is_foreground_process, process_count_label, process_executable_path, process_failure_key,
        process_list::catalog_process_executable_path, process_session_id, ProtectedProcesses,
    },
    rules::{execution_failure_suppression_threshold, ExecutionFailureTracker},
    runtime::observations::CycleObservations,
};

use super::PriorityProcessTier;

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
    non_release_failures: GpuPriorityFailures,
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
        self.non_release_failures = GpuPriorityFailures::default();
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

        let requires_focus = settings.foreground_detection_enabled
            && (settings.child_protection.focused_app_children
                || settings.foreground_priority != settings.background_priority);
        if requires_focus && foreground_process_id.is_none() {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown", None);
        }

        let current_process_id = std::process::id();
        let Some(current_session_id) = process_session_id(current_process_id) else {
            return self.paused_snapshot(
                controller,
                action_log,
                "current Windows session is unknown",
                None,
            );
        };

        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(err) => {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    "process list unavailable",
                    Some(err),
                );
            }
        };

        let visible_processes = if settings.visible_window_detection_enabled {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    "visible windows are unavailable",
                    None,
                );
            };
            ProtectedProcesses::capture(processes.as_ref(), false, None, process_ids)
        } else {
            ProtectedProcesses::default()
        };

        let foreground_executable_path = foreground_process_id
            .filter(|_| settings.foreground_detection_enabled)
            .and_then(|id| catalog_process_executable_path(&processes, id));
        let foreground_process_id =
            foreground_process_id.filter(|_| foreground_executable_path.is_some());
        let focus_unknown =
            settings.foreground_detection_enabled && foreground_process_id.is_none();
        if focus_unknown && requires_focus {
            return self.paused_snapshot(controller, action_log, "foreground app is unknown", None);
        }
        let scanned_processes = processes.len();

        let child_protection = observations.priority_child_protection(
            settings.child_protection,
            &processes,
            foreground_process_id,
            &visible_processes,
        );
        let service_process_ids = observations.service_process_ids();
        let mut target_processes = BTreeMap::new();
        let mut skipped_processes = 0;
        let target_filter = super::PriorityTargetFilter::new(
            current_process_id,
            (!allow_cross_session_process_control).then_some(current_session_id),
            process_guard,
        );
        self.restrictions
            .begin_scan(controller.managed_process_ids());
        for process in processes.iter() {
            // A focus or rule change can temporarily remove a live target.
            // Use the current inventory to retire instances, not the eligible set.
            let restricted = self.restrictions.observe(process.id, process.creation_time);
            if !target_filter.allows_set_information(process) {
                continue;
            }

            let Some(executable_path) = process_executable_path(process)
                .and_then(|path| path.into_os_string().into_string().ok())
            else {
                continue;
            };
            let Some(creation_time) = process.creation_time else {
                continue;
            };
            let path = Path::new(&executable_path);
            let foreground = is_foreground_process(
                process.id,
                path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
            );
            let visible_window = !foreground
                && settings.visible_window_detection_enabled
                && visible_processes.contains(process.id, path);
            let tier = PriorityProcessTier::from_flags(foreground, visible_window);
            if tier == PriorityProcessTier::Background && child_protection.contains(process.id) {
                continue;
            }
            let allow_default = service_process_ids
                .as_deref()
                .is_ok_and(|ids| process.is_interactive_non_service(ids));
            let policy = priority_policy(settings, &executable_path, tier, allow_default);
            if focus_unknown
                && policy
                    != priority_policy(
                        settings,
                        &executable_path,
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
            if let Some((priority, preservation)) = policy {
                if restricted {
                    skipped_processes += 1;
                    continue;
                }
                target_processes.insert(
                    process.id,
                    (
                        process.name.clone(),
                        executable_path,
                        priority,
                        preservation,
                        creation_time,
                    ),
                );
            }
        }
        self.restrictions.finish_scan();

        let active_target_names = target_processes
            .values()
            .map(|(_, path, _, _, _)| process_failure_key(path))
            .collect::<BTreeSet<_>>();
        self.failure_suppression.retain_keys(&active_target_names);
        self.pending_skips.retain(|(id, creation_time), _| {
            target_processes
                .get(id)
                .is_some_and(|(_, _, _, _, current)| current == creation_time)
        });
        let active_targets = target_processes
            .iter()
            .map(|(process_id, (_, executable_path, _, _, creation_time))| {
                ProcessTargetKey::new(*process_id, *creation_time, Path::new(executable_path))
            })
            .collect::<BTreeSet<ProcessTargetKey>>();

        let mut auto_excluded_processes = BTreeSet::new();
        let mut claims = Vec::new();
        for (process_id, (process_name, executable_path, priority, preservation, creation_time)) in
            target_processes
        {
            if self.is_process_suppressed(
                process_id,
                &process_name,
                &executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            claims.push((
                GpuPriorityClaim {
                    target: ProcessControlTarget::automatic(
                        process_id,
                        process_name,
                        PathBuf::from(executable_path.as_str()),
                        creation_time,
                    )
                    .with_process_guard(process_guard),
                    owner: ControlOwner::GpuPriority,
                    priority,
                    preservation,
                },
                executable_path,
            ));
        }

        let release_failures = self.release_non_targets(
            controller,
            &active_targets,
            action_log,
            "process is excluded or no longer matches GPU priority defaults",
        );
        let mut denied_processes = 0;
        let mut applied_log_count = 0;
        for (claim, executable_path) in claims {
            let process_id = claim.target.id;
            let instance = (process_id, claim.target.creation_time);
            let process_name = claim.target.name.clone();
            let result = controller.apply_policy_claim(claim, allow_cross_session_process_control);
            self.observe_skip_result(instance, &executable_path, &result, action_log);
            match result {
                Ok(GpuPriorityApplyOutcome::Win32kRestricted(_)) => {
                    self.restrictions.remember(instance);
                    skipped_processes += 1;
                }
                Ok(GpuPriorityApplyOutcome::Applied) => {
                    applied_log_count += 1;
                    self.failure_suppression
                        .clear_process_failure(&executable_path);
                }
                Ok(GpuPriorityApplyOutcome::Unchanged) => {
                    self.failure_suppression
                        .clear_process_failure(&executable_path);
                }
                Ok(GpuPriorityApplyOutcome::Preserved) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(&executable_path);
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                }
                Err(ProcessControlError::AccessDenied(_)) => {
                    skipped_processes += 1;
                    denied_processes += 1;
                }
                Err(ProcessControlError::Unavailable(_)) => {
                    skipped_processes += 1;
                }
                Err(error) => {
                    record_process_mutation_failure(
                        &mut self.failure_suppression,
                        &executable_path,
                        &error,
                    );
                    self.non_release_failures.record(
                        "Apply",
                        process_id,
                        &process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }
        self.record_pending_log_summaries(applied_log_count, Instant::now(), action_log);

        let failures = self.with_non_release_failures(release_failures);
        GpuPrioritySnapshot {
            enabled: true,
            scanned_processes,
            adjusted_processes: controller.policy_managed_process_count(),
            skipped_processes,
            denied_processes,
            failed_processes: failures.count,
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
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
        self.non_release_failures = GpuPriorityFailures::default();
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

    fn with_non_release_failures(&self, release: GpuPriorityFailures) -> GpuPriorityFailures {
        GpuPriorityFailures {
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
    ) -> GpuPriorityFailures {
        let summary = controller.release_policy_except(active_targets);
        self.record_release_summary(summary, action_log, reason, true)
    }

    fn clear_all(
        &mut self,
        controller: &mut GpuPriorityController<impl GpuPriorityPlatform>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> GpuPriorityFailures {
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
    ) -> GpuPriorityFailures {
        let mut failures = GpuPriorityFailures::default();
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
            | ProcessControlError::Unavailable(cause) = &failure.error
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

    fn is_process_suppressed(
        &mut self,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = self
            .failure_suppression
            .process_suppression(executable_path);
        if !suppression.suppressed {
            return false;
        }
        if suppression.newly_suppressed {
            auto_excluded_processes.insert(executable_path.to_owned());
            action_log.record(
                ActionLogFeature::GpuPriority,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying GPU Priority after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }
        true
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

#[derive(Default)]
struct GpuPriorityFailures {
    count: usize,
    last_error: Option<String>,
}

impl GpuPriorityFailures {
    fn record(
        &mut self,
        action: &str,
        process_id: u32,
        process_name: &str,
        error: ProcessControlError,
        action_log: Option<&mut ActionLog>,
    ) {
        let message = error.to_string();
        if self.last_error.is_none() {
            self.last_error = Some(format!("{action} {process_name} ({process_id}): {message}"));
        }
        self.count += 1;
        if let Some(action_log) = action_log {
            action_log.record(
                ActionLogFeature::GpuPriority,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Failed,
                message,
            );
        }
    }
}

#[cfg(test)]
mod tests;
