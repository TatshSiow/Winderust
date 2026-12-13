use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{MemoryPrioritySettings, ProcessMemoryPriority},
    control::{
        memory_priority::{
            MemoryPriorityApplyOutcome, MemoryPriorityClaim, MemoryPriorityController,
            MemoryPriorityPreservation, MemoryPriorityReleaseSummary,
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

#[derive(Debug, Clone)]
pub struct MemoryPriorityTarget {
    pub process_id: u32,
    pub process_name: String,
    pub executable_path: String,
    pub creation_time: u64,
    pub priority: ProcessMemoryPriority,
    pub foreground: bool,
    pub visible_window: bool,
    pub preserve_foreground_priority: bool,
    pub preserve_visible_window_priority: bool,
    pub preserve_background_priority: bool,
}

impl MemoryPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives the shared runtime observations and controller"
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
        if !automation_enabled {
            return self.disabled_snapshot(
                controller,
                ControlOwner::MemoryPriority,
                ActionLogFeature::MemoryPriority,
                action_log,
                "automation disabled",
            );
        }

        if !settings.enabled {
            return self.disabled_snapshot(
                controller,
                ControlOwner::MemoryPriority,
                ActionLogFeature::MemoryPriority,
                action_log,
                "memory priority defaults disabled",
            );
        }

        let requires_focus = settings.foreground_detection_enabled
            && (settings.child_protection.focused_app_children
                || settings.foreground_priority != settings.background_priority);
        if requires_focus && foreground_process_id.is_none() {
            return self.pause_rules_for_unknown_focus(controller, action_log);
        }

        let current_process_id = std::process::id();
        let Some(current_session_id) = process_session_id(current_process_id) else {
            return self.paused_snapshot(
                controller,
                ControlOwner::MemoryPriority,
                ActionLogFeature::MemoryPriority,
                action_log,
                "current Windows session is unknown",
                None,
            );
        };

        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                return self.paused_snapshot(
                    controller,
                    ControlOwner::MemoryPriority,
                    ActionLogFeature::MemoryPriority,
                    action_log,
                    "process list unavailable",
                    Some(error),
                );
            }
        };

        let foreground_executable_path = foreground_process_id
            .filter(|_| settings.foreground_detection_enabled)
            .and_then(|id| catalog_process_executable_path(&processes, id));
        let foreground_process_id =
            foreground_process_id.filter(|_| foreground_executable_path.is_some());
        let focus_unknown =
            settings.foreground_detection_enabled && foreground_process_id.is_none();
        if focus_unknown && requires_focus {
            return self.pause_rules_for_unknown_focus(controller, action_log);
        }

        let visible_processes = if settings.visible_window_detection_enabled {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                return self.paused_snapshot(
                    controller,
                    ControlOwner::MemoryPriority,
                    ActionLogFeature::MemoryPriority,
                    action_log,
                    "visible windows are unavailable",
                    Some("Paused: visible windows are unavailable.".to_owned()),
                );
            };
            ProtectedProcesses::capture(processes.as_ref(), false, None, process_ids)
        } else {
            ProtectedProcesses::default()
        };

        let child_protection = observations.priority_child_protection(
            settings.child_protection,
            &processes,
            foreground_process_id,
            &visible_processes,
        );
        let service_process_ids = observations.service_process_ids();
        let mut targets = Vec::new();
        for process in processes.iter() {
            if process.is_critical != Some(false)
                || !process.can_set_information
                || process_guard.excludes(&process.name)
                || should_skip_process(
                    process.id,
                    current_process_id,
                    current_session_id,
                    allow_cross_session_process_control,
                )
            {
                continue;
            }

            let (Some(executable_path), Some(creation_time)) =
                (process_executable_path(process), process.creation_time)
            else {
                continue;
            };
            let foreground = is_foreground_process(
                process.id,
                &executable_path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
            );
            let visible_window = !foreground
                && settings.visible_window_detection_enabled
                && visible_processes.contains(process.id, &executable_path);
            let tier = PriorityProcessTier::from_flags(foreground, visible_window);
            if tier == PriorityProcessTier::Background && child_protection.contains(process.id) {
                continue;
            }
            let Some(path) = executable_path.to_str() else {
                continue;
            };
            let allow_default = service_process_ids
                .as_deref()
                .is_ok_and(|ids| process.is_interactive_non_service(ids));
            let policy = rule_priority_policy(settings, path, tier, allow_default);
            if focus_unknown
                && policy
                    != rule_priority_policy(
                        settings,
                        path,
                        PriorityProcessTier::Foreground,
                        allow_default,
                    )
            {
                return self.pause_rules_for_unknown_focus(controller, action_log);
            }
            let Some((priority, _)) = policy else {
                continue;
            };
            targets.push(MemoryPriorityTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: path.to_owned(),
                creation_time,
                priority,
                foreground,
                visible_window,
                preserve_foreground_priority: settings.preserve_foreground_priority,
                preserve_visible_window_priority: settings.preserve_visible_window_priority,
                preserve_background_priority: settings.preserve_background_priority,
            });
        }

        let mut snapshot = self.update(
            controller,
            ControlOwner::MemoryPriority,
            targets,
            process_guard,
            true,
            allow_cross_session_process_control,
            ActionLogFeature::MemoryPriority,
            action_log,
        );
        snapshot.enabled = true;
        snapshot
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the policy manager keeps owner, access, and reporting context explicit"
    )]
    pub fn update(
        &mut self,
        controller: &mut MemoryPriorityController,
        owner: ControlOwner,
        targets: Vec<MemoryPriorityTarget>,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
    ) -> MemoryPrioritySnapshot {
        if !automation_enabled {
            return self.disabled_snapshot(
                controller,
                owner,
                action_log_feature,
                action_log,
                "automation disabled",
            );
        }

        let active_targets = targets
            .iter()
            .map(memory_priority_target_key)
            .collect::<BTreeSet<_>>();
        let target_names = targets
            .iter()
            .map(|target| process_failure_key(&target.executable_path))
            .collect::<BTreeSet<_>>();
        self.failure_suppression.retain_keys(&target_names);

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

            let tier = PriorityProcessTier::from_flags(target.foreground, target.visible_window);
            let preservation = memory_priority_preservation(
                tier,
                target.preserve_foreground_priority,
                target.preserve_visible_window_priority,
                target.preserve_background_priority,
            );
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
                preservation,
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
                    failures.record(
                        "Apply",
                        target.process_id,
                        &target.process_name,
                        error,
                        action_log_feature,
                        action_log,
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

    fn pause_rules_for_unknown_focus(
        &mut self,
        controller: &mut MemoryPriorityController,
        action_log: &mut ActionLog,
    ) -> MemoryPrioritySnapshot {
        self.paused_snapshot(
            controller,
            ControlOwner::MemoryPriority,
            ActionLogFeature::MemoryPriority,
            action_log,
            "foreground app is unknown",
            None,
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
            failures.count += 1;
            failures.last_error.get_or_insert(error);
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
        status.failed_processes = failures.count;
        status.last_error = failures.last_error;
        status
    }

    pub(crate) fn with_static_release_status(
        &self,
        controller: &MemoryPriorityController,
        mut status: MemoryPrioritySnapshot,
    ) -> MemoryPrioritySnapshot {
        let base = &self.static_base_failures;
        let mut pending_error = None;
        status.failed_processes = base.count;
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
            base.last_error.clone().or(pending_error)
        } else {
            pending_error.or_else(|| base.last_error.clone())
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
                        failures.count += 1;
                        failures.last_error.get_or_insert(diagnostic);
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
        let suppression = self
            .failure_suppression
            .process_suppression(executable_path);
        if !suppression.suppressed {
            return false;
        }

        if suppression.newly_suppressed {
            auto_excluded_processes.insert(executable_path.to_owned());
            action_log.record(
                action_log_feature,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying memory priority after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }
        true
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
    count: usize,
    last_error: Option<String>,
    first_release_error: Option<String>,
    ordinary_release_first: bool,
}

impl MemoryPriorityFailures {
    fn record(
        &mut self,
        action: &str,
        process_id: u32,
        process_name: &str,
        error: ProcessControlError,
        action_log_feature: ActionLogFeature,
        action_log: &mut ActionLog,
    ) {
        let message = error.to_string();
        if self.last_error.is_none() {
            self.last_error = Some(format!("{action} {process_name} ({process_id}): {message}"));
        }
        self.count += 1;
        action_log.record(
            action_log_feature,
            Some(process_id),
            process_name.to_owned(),
            ActionLogResult::Failed,
            message,
        );
    }
}

fn memory_priority_target_key(target: &MemoryPriorityTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
}

fn rule_priority_policy(
    settings: &MemoryPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessMemoryPriority, MemoryPriorityPreservation)> {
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
    let preservation = memory_priority_preservation(
        tier,
        settings.preserve_foreground_priority,
        settings.preserve_visible_window_priority,
        settings.preserve_background_priority,
    );
    Some((priority, preservation))
}

fn memory_priority_preservation(
    tier: PriorityProcessTier,
    preserve_foreground: bool,
    preserve_visible_window: bool,
    preserve_background: bool,
) -> MemoryPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if preserve_foreground => {
            MemoryPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if preserve_visible_window => {
            MemoryPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if preserve_background => {
            MemoryPriorityPreservation::PreserveLower
        }
        _ => MemoryPriorityPreservation::Exact,
    }
}

fn should_skip_process(
    process_id: u32,
    current_process_id: u32,
    current_session_id: u32,
    allow_cross_session_process_control: bool,
) -> bool {
    super::skip_priority_target(process_id, current_process_id)
        || (!allow_cross_session_process_control
            && process_session_id(process_id) != Some(current_session_id))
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
    use crate::config::ProcessMemoryPrioritySetting;

    #[test]
    fn quick_actions_require_a_concrete_memory_priority() {
        assert_eq!(ProcessMemoryPrioritySetting::Default.priority(), None);
        assert_eq!(
            ProcessMemoryPrioritySetting::Low.priority(),
            Some(ProcessMemoryPriority::Low)
        );
    }

    #[test]
    fn tier_preservation_matches_focus_visible_and_background_contract() {
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::Foreground, true, true, true),
            MemoryPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::VisibleWindow, true, true, true),
            MemoryPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            memory_priority_preservation(PriorityProcessTier::Background, true, true, true),
            MemoryPriorityPreservation::PreserveLower
        );
    }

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
}
