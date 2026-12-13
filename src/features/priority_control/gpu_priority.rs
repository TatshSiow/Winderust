use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{GpuPrioritySettings, ProcessGpuPriority},
    control::{
        gpu_priority::{
            GpuPriorityApplyOutcome, GpuPriorityClaim, GpuPriorityController,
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

use crate::config::ProcessGuardSettings;

const GPU_PRIORITY_SUMMARY_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Process ID and creation time distinguish simultaneous instances and reused IDs.
type ProcessInstance = (u32, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuPrioritySkip {
    Unavailable,
    AccessDenied,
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
    pending_skips: BTreeMap<ProcessInstance, GpuPrioritySkip>,
    pending_apply_log_count: usize,
    pending_skip_log: BTreeMap<ProcessInstance, GpuPrioritySkip>,
    last_apply_summary_logged_at: Option<Instant>,
    last_skip_summary_logged_at: Option<Instant>,
}

impl GpuPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local controller and observations are clearer here than an argument bundle"
    )]
    pub fn update(
        &mut self,
        controller: &mut GpuPriorityController,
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
            self.pending_skips.clear();
            self.pending_skip_log.clear();
            self.last_skip_summary_logged_at = None;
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
        for process in processes.iter() {
            if super::skip_priority_target(process.id, current_process_id)
                || process.is_critical != Some(false)
                || !process.can_set_information
                || (!allow_cross_session_process_control
                    && process_session_id(process.id) != Some(current_session_id))
                || process_guard.excludes(&process.name)
            {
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

        let mut skipped_processes = 0;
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
            self.observe_skip_result(instance, &executable_path, &result);
            match result {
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
        controller: &mut GpuPriorityController,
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
        controller: &mut GpuPriorityController,
        active_targets: &BTreeSet<ProcessTargetKey>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> GpuPriorityFailures {
        let summary = controller.release_policy_except(active_targets);
        self.record_release_summary(summary, action_log, reason, true)
    }

    fn clear_all(
        &mut self,
        controller: &mut GpuPriorityController,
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
            let skip_reason = match &failure.error {
                ProcessControlError::AccessDenied(_) => Some("access was denied"),
                ProcessControlError::Unavailable(_) => Some("GPU priority was unavailable"),
                _ => None,
            };
            if let Some(skip_reason) = skip_reason {
                if report_failures {
                    action_log.record(
                        ActionLogFeature::GpuPriority,
                        Some(failure.process_id),
                        failure.process_name,
                        ActionLogResult::Skipped,
                        format!("Skipped restoring previous GPU priority because {skip_reason}: {reason}."),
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

    fn observe_skip_result(
        &mut self,
        instance: ProcessInstance,
        executable_path: &str,
        result: &Result<GpuPriorityApplyOutcome, ProcessControlError>,
    ) {
        match result {
            Err(ProcessControlError::Unavailable(_)) => {
                if self
                    .pending_skips
                    .insert(instance, GpuPrioritySkip::Unavailable)
                    != Some(GpuPrioritySkip::Unavailable)
                {
                    // Preserve a denial observed earlier in this summary window.
                    self.pending_skip_log
                        .entry(instance)
                        .or_insert(GpuPrioritySkip::Unavailable);
                }
            }
            Err(ProcessControlError::AccessDenied(_)) => {
                self.failure_suppression
                    .suppress_process_failure(executable_path);
                // A sibling can clear path-level suppression while this
                // instance still has a denied result.
                if self
                    .pending_skips
                    .insert(instance, GpuPrioritySkip::AccessDenied)
                    != Some(GpuPrioritySkip::AccessDenied)
                {
                    self.pending_skip_log
                        .insert(instance, GpuPrioritySkip::AccessDenied);
                }
            }
            _ => {
                self.pending_skips.remove(&instance);
            }
        }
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

        if !self.pending_skip_log.is_empty()
            && gpu_priority_summary_log_due(self.last_skip_summary_logged_at, now)
        {
            let access_denied_count = self
                .pending_skip_log
                .values()
                .filter(|reason| **reason == GpuPrioritySkip::AccessDenied)
                .count();
            let unavailable_count = self.pending_skip_log.len() - access_denied_count;
            self.pending_skip_log.clear();
            self.last_skip_summary_logged_at = Some(now);
            action_log.record(
                ActionLogFeature::GpuPriority,
                None,
                "",
                ActionLogResult::Skipped,
                gpu_priority_skip_summary_message(unavailable_count, access_denied_count),
            );
        }
    }
}

fn gpu_priority_apply_summary_message(count: usize) -> String {
    format!("GPU priority updated for {}.", process_count_label(count))
}

fn gpu_priority_skip_summary_message(
    unavailable_count: usize,
    access_denied_count: usize,
) -> String {
    let total = unavailable_count + access_denied_count;
    match (unavailable_count, access_denied_count) {
        (unavailable, 0) => format!(
            "GPU priority was unavailable for {}.",
            process_count_label(unavailable)
        ),
        (0, denied) => format!(
            "Skipped GPU priority for {} because access was denied.",
            process_count_label(denied)
        ),
        (unavailable, denied) => format!(
            "Skipped GPU priority for {}. GPU priority was unavailable for {}, and access was denied for {}.",
            process_count_label(total),
            process_count_label(unavailable),
            process_count_label(denied)
        ),
    }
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
mod tests {
    use super::*;
    use crate::{config::ProcessGpuPrioritySetting, foreground::ProcessInfo};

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
        let mut manager = GpuPriorityManager::default();
        let mut controller = GpuPriorityController::default();
        let mut action_log = ActionLog::default();
        let mut settings = GpuPrioritySettings {
            enabled: true,
            foreground_priority: ProcessGpuPrioritySetting::Idle,
            background_priority: ProcessGpuPrioritySetting::Default,
            ..Default::default()
        };
        let mut update = |settings: &GpuPrioritySettings| {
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
        settings.foreground_priority = ProcessGpuPrioritySetting::Default;
        settings.child_protection.focused_app_children = false;
        let uniform = update(&settings);
        assert!(!uniform.observation_paused);
        assert_eq!(uniform.scanned_processes, 1);
    }

    #[test]
    fn repeated_failures_emit_one_gpu_auto_exclusion_and_success_resets_it() {
        let mut manager = GpuPriorityManager::default();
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
        assert_eq!(log.entries()[0].feature, ActionLogFeature::GpuPriority);

        manager.failure_suppression.clear_process_failure(path);
        auto_excluded.clear();
        assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
    }

    #[test]
    fn gpu_context_pending_state_is_independent_for_sibling_processes() {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        let now = Instant::now();
        let path = r"C:\Apps\app.exe";
        let ready = (42, 100);
        let waiting = (43, 101);
        let missing = Err(ProcessControlError::Unavailable(
            "GPU context unavailable".to_owned(),
        ));
        let unchanged = Ok(GpuPriorityApplyOutcome::Unchanged);

        // A ready process and a waiting process can share one executable.
        // The ready result used to clear the waiting process's pending state.
        manager.observe_skip_result(ready, path, &unchanged);
        manager.observe_skip_result(waiting, path, &missing);
        manager.record_pending_log_summaries(0, now, &mut log);
        manager.observe_skip_result(ready, path, &unchanged);
        manager.observe_skip_result(waiting, path, &missing);
        assert!(manager.pending_skip_log.is_empty());
        manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL, &mut log);

        assert_eq!(
            manager.pending_skips,
            BTreeMap::from([(waiting, GpuPrioritySkip::Unavailable)])
        );
        assert_eq!(log.entries().len(), 1);
        assert!(manager.failure_suppression.is_empty());

        // If both siblings wait, each is its own pending instance.
        manager.observe_skip_result(ready, path, &missing);
        assert_eq!(manager.pending_skips.len(), 2);
        manager.observe_skip_result(waiting, path, &unchanged);
        assert_eq!(
            manager.pending_skips,
            BTreeMap::from([(ready, GpuPrioritySkip::Unavailable)])
        );
    }

    #[test]
    fn gpu_summary_counts_each_instance_once_through_reentry_and_pid_reuse() {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        let now = Instant::now();
        let first = (42, 100);
        let replacement = (42, 200);
        let denied = (43, 110);
        let path = r"C:\Apps\app.exe";
        let denied_path = r"C:\Apps\restricted.exe";
        let missing = Err(ProcessControlError::Unavailable(
            "GPU context unavailable".to_owned(),
        ));
        let identity_unavailable = Err(ProcessControlError::Unavailable(
            "GetProcessTimes(42) failed with error 5.".to_owned(),
        ));
        let access_denied = Err(ProcessControlError::AccessDenied(
            "Windows denied access".to_owned(),
        ));

        manager.observe_skip_result((1, 50), path, &missing);
        manager.record_pending_log_summaries(1, now, &mut log);
        assert_eq!(log.entries().len(), 2);
        manager.observe_skip_result(first, path, &missing);
        manager.observe_skip_result(first, path, &Ok(GpuPriorityApplyOutcome::Unchanged));
        manager.observe_skip_result(first, path, &missing);
        manager.observe_skip_result(first, path, &Err(ProcessControlError::ProcessExited));
        manager.observe_skip_result(replacement, path, &identity_unavailable);
        manager.observe_skip_result(replacement, path, &Ok(GpuPriorityApplyOutcome::Applied));
        manager.observe_skip_result(denied, denied_path, &missing);
        manager.observe_skip_result(denied, denied_path, &access_denied);
        manager.observe_skip_result(denied, denied_path, &missing);
        manager.record_pending_log_summaries(2, now + Duration::from_secs(1), &mut log);
        assert_eq!(log.entries().len(), 2);
        manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL, &mut log);

        let entries = log.entries();
        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[1].reason,
            "GPU priority was unavailable for 1 process."
        );
        assert_eq!(entries[2].reason, "GPU priority updated for 2 processes.");
        assert_eq!(
            entries[3].reason,
            "Skipped GPU priority for 3 processes. GPU priority was unavailable for 2 processes, and access was denied for 1 process."
        );
        assert!(manager.pending_skip_log.is_empty());
    }

    #[test]
    fn gpu_denial_logging_preserves_path_suppression_and_tracks_exact_instances() {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        let path = r"C:\Apps\restricted.exe";
        let denied = (42, 100);
        let sibling = (43, 101);
        let error = Err(ProcessControlError::AccessDenied(
            "Processes in another Windows session cannot be modified.".to_owned(),
        ));

        manager.observe_skip_result(denied, path, &error);
        manager.record_pending_log_summaries(0, Instant::now(), &mut log);
        assert_eq!(
            log.entries()[0].reason,
            "Skipped GPU priority for 1 process because access was denied."
        );

        // A successful sibling can clear the executable's suppression. A new
        // denial from the same still-denied instance must not start another log.
        manager.failure_suppression.clear_process_failure(path);
        manager.observe_skip_result(denied, path, &error);
        assert!(manager.pending_skip_log.is_empty());
        // A distinct observed denial is still counted even when the path
        // already has a failure tracker entry.
        manager.observe_skip_result(sibling, path, &error);
        assert!(
            manager
                .failure_suppression
                .process_suppression(path)
                .suppressed
        );
        assert_eq!(
            manager.pending_skip_log,
            BTreeMap::from([(sibling, GpuPrioritySkip::AccessDenied)])
        );
    }

    #[test]
    fn gpu_observation_pause_preserves_the_skip_summary_window() {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        let mut controller = GpuPriorityController::default();
        let now = Instant::now();
        let path = r"C:\Apps\app.exe";
        let missing = Err(ProcessControlError::Unavailable(
            "GPU context unavailable".to_owned(),
        ));
        let waiting = (42, 100);

        manager.observe_skip_result((1, 50), path, &missing);
        manager.record_pending_log_summaries(0, now, &mut log);
        manager.observe_skip_result(waiting, path, &missing);
        manager.paused_snapshot(
            &mut controller,
            &mut log,
            "temporary observation pause",
            None,
        );
        manager.observe_skip_result(waiting, path, &missing);
        manager.record_pending_log_summaries(0, now + Duration::from_secs(1), &mut log);

        assert_eq!(log.entries().len(), 1);
        assert_eq!(manager.pending_skip_log.len(), 1);
    }

    #[test]
    fn focus_visible_and_background_preservation_directions_are_explicit() {
        let mut settings = GpuPrioritySettings::default();
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Foreground),
            GpuPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            GpuPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Background),
            GpuPriorityPreservation::PreserveLower
        );
        settings.preserve_visible_window_priority = false;
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            GpuPriorityPreservation::Exact
        );
    }
}
