use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{ProcessGuardSettings, ProcessPrioritySettings},
    control::{
        priority_efficiency::{
            PriorityClassClaim, PriorityClassPreservation, PriorityClassValue,
            PriorityEfficiencyController, PriorityEfficiencyReleaseSummary,
            ProcessPropertyApplyOutcome,
        },
        process::{
            ControlOwner, ProcessControlError, ProcessControlTarget, ProcessGuardOperation,
            ProcessTargetKey,
        },
    },
    foreground::{
        is_builtin_process_excluded, is_foreground_process, is_process_guard_override_path,
        process_executable_path, process_failure_key,
        process_list::catalog_process_executable_path, process_session_id, ProtectedProcesses,
    },
    rules::{execution_failure_suppression_threshold, ExecutionFailureTracker},
    runtime::observations::CycleObservations,
};

use super::PriorityProcessTier;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessPrioritySnapshot {
    pub enabled: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub(crate) efficiency_mode_shadowed_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct ProcessPriorityManager {
    failure_suppression: ExecutionFailureTracker,
    guarded_access_denials: BTreeMap<ProcessTargetKey, String>,
    non_release_failures: ProcessPriorityFailures,
    release_error_reported: bool,
}

struct ProcessPriorityTarget {
    process_id: u32,
    process_name: String,
    executable_path: String,
    creation_time: u64,
    priority: PriorityClassValue,
    preservation: PriorityClassPreservation,
    guarded: bool,
}

impl ProcessPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives shared observations and its controller"
    )]
    pub(crate) fn update(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        settings: &ProcessPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = ProcessPriorityFailures::default();
        if !automation_enabled {
            return self.disabled_snapshot(controller, action_log, "automation disabled");
        }
        if !settings.enabled {
            return self.disabled_snapshot(
                controller,
                action_log,
                "Process priority defaults disabled",
            );
        }

        let requires_focus = settings.foreground_detection_enabled
            && (settings.child_protection.focused_app_children
                || settings.foreground_priority != settings.background_priority);
        if requires_focus && foreground_process_id.is_none() {
            return self.pause_for_unknown_focus(controller, action_log);
        }

        // SAFETY: GetCurrentProcessId takes no arguments and has no caller requirements.
        let current_process_id = unsafe { GetCurrentProcessId() };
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
            .and_then(|id| catalog_process_executable_path(&processes, id));
        let foreground_process_id =
            foreground_process_id.filter(|_| foreground_executable_path.is_some());
        let focus_unknown =
            settings.foreground_detection_enabled && foreground_process_id.is_none();
        if focus_unknown && requires_focus {
            return self.pause_for_unknown_focus(controller, action_log);
        }

        let scanned_processes = processes.len();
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
        let child_protection = observations.priority_child_protection(
            settings.child_protection,
            &processes,
            foreground_process_id,
            &visible_processes,
        );
        let service_ids = observations.service_process_ids();
        let mut targets = Vec::new();
        for process in processes.iter() {
            let guarded = is_builtin_process_excluded(&process.name);
            if process.id == 0
                || process.id == current_process_id
                || process.is_critical != Some(false)
                || (!process.can_set_information && !guarded)
                || (guarded && process_guard.is_enabled(&process.name))
                || (!allow_cross_session_process_control
                    && process_session_id(process.id) != Some(current_session_id))
            {
                continue;
            }
            let (Some(executable_path), Some(creation_time)) =
                (process_executable_path(process), process.creation_time)
            else {
                continue;
            };
            if guarded
                && (!is_process_guard_override_path(&executable_path)
                    || executable_path
                        .to_str()
                        .is_none_or(|path| process_guard.is_enabled(path)))
            {
                continue;
            }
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
            let Some(executable_path) = executable_path.to_str() else {
                continue;
            };
            let allow_default = service_ids
                .as_deref()
                .is_ok_and(|ids| process.is_interactive_non_service(ids));
            let policy = priority_policy(settings, executable_path, tier, guarded, allow_default);
            if focus_unknown
                && policy
                    != priority_policy(
                        settings,
                        executable_path,
                        PriorityProcessTier::Foreground,
                        guarded,
                        allow_default,
                    )
            {
                return self.pause_for_unknown_focus(controller, action_log);
            }
            let Some((priority, preservation)) = policy else {
                continue;
            };
            targets.push(ProcessPriorityTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: executable_path.to_owned(),
                creation_time,
                priority,
                preservation,
                guarded,
            });
        }

        let active_targets = targets
            .iter()
            .map(process_priority_target_key)
            .collect::<BTreeSet<_>>();
        let active_target_names = targets
            .iter()
            .map(|target| process_failure_key(&target.executable_path))
            .collect::<BTreeSet<_>>();
        self.failure_suppression.retain_keys(&active_target_names);
        self.guarded_access_denials
            .retain(|key, _| active_targets.contains(key));

        self.record_policy_release(
            controller
                .release_priority_policy_except(ControlOwner::ProcessPriority, &active_targets),
            action_log,
            "process is excluded or no longer matches Process Priority defaults",
        );
        let mut skipped_processes = 0;
        let mut efficiency_mode_shadowed_processes = 0;
        let mut applied_processes = 0;
        let mut auto_excluded_processes = BTreeSet::new();

        for target in targets {
            let guard_key = target.guarded.then(|| process_priority_target_key(&target));
            if guard_key
                .as_ref()
                .is_some_and(|key| self.guarded_access_denials.contains_key(key))
            {
                continue;
            }
            if self.is_process_suppressed(
                target.process_id,
                &target.process_name,
                &target.executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            let control_target = ProcessControlTarget::automatic(
                target.process_id,
                target.process_name.clone(),
                PathBuf::from(&target.executable_path),
                target.creation_time,
            );
            let claim = PriorityClassClaim {
                target: if target.guarded {
                    control_target
                        .with_process_guard_exception(ProcessGuardOperation::ProcessPriority)
                } else {
                    control_target
                },
                owner: ControlOwner::ProcessPriority,
                priority: target.priority,
                preservation: target.preservation,
            };
            match controller.apply_priority_claim(claim, allow_cross_session_process_control) {
                Ok(ProcessPropertyApplyOutcome::Applied) => {
                    applied_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(&target.executable_path);
                }
                Ok(
                    outcome @ (ProcessPropertyApplyOutcome::Unchanged
                    | ProcessPropertyApplyOutcome::Shadowed),
                ) => {
                    // Efficiency Mode is the only automatic priority claim above Process Priority.
                    if outcome == ProcessPropertyApplyOutcome::Shadowed {
                        efficiency_mode_shadowed_processes += 1;
                    }
                    self.failure_suppression
                        .clear_process_failure(&target.executable_path);
                }
                Ok(ProcessPropertyApplyOutcome::Preserved) => {
                    skipped_processes += 1;
                    self.failure_suppression
                        .clear_process_failure(&target.executable_path);
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                }
                Err(ProcessControlError::AccessDenied(message)) => {
                    let result = if let Some(key) = guard_key {
                        self.guarded_access_denials.insert(
                            key,
                            format!(
                                "Apply {} ({}): {message}",
                                target.process_name, target.process_id
                            ),
                        );
                        ActionLogResult::Failed
                    } else {
                        skipped_processes += 1;
                        self.failure_suppression
                            .suppress_process_failure(&target.executable_path);
                        ActionLogResult::Skipped
                    };
                    action_log.record(
                        ActionLogFeature::ProcessPriority,
                        Some(target.process_id),
                        target.process_name,
                        result,
                        message,
                    );
                }
                Err(error) => {
                    self.failure_suppression
                        .record_process_failure(&target.executable_path);
                    self.non_release_failures.record(
                        target.process_id,
                        &target.process_name,
                        error,
                        action_log,
                    );
                }
            }
        }
        if applied_processes > 0 {
            action_log.record(
                ActionLogFeature::ProcessPriority,
                None,
                "",
                ActionLogResult::Applied,
                format!("Priority updated for {applied_processes} process(es)."),
            );
        }

        self.with_release_status(
            controller,
            ProcessPrioritySnapshot {
                enabled: true,
                scanned_processes,
                adjusted_processes: controller
                    .policy_managed_process_count(ControlOwner::ProcessPriority),
                skipped_processes,
                efficiency_mode_shadowed_processes,
                auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
                ..Default::default()
            },
        )
    }

    pub(crate) fn reported_release_is_resolved(
        &self,
        controller: &PriorityEfficiencyController,
    ) -> bool {
        self.release_error_reported
            && controller
                .process_priority_release_failures()
                .next()
                .is_none()
    }

    pub(crate) fn report_release_retry(
        &mut self,
        controller: &PriorityEfficiencyController,
        restored: usize,
        mut status: ProcessPrioritySnapshot,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        Self::record_restoration(action_log, restored, "restoration retry completed");
        status.auto_excluded_processes.clear();
        if status.enabled && !status.observation_paused {
            status.adjusted_processes =
                controller.policy_managed_process_count(ControlOwner::ProcessPriority);
        }
        self.with_release_status(controller, status)
    }

    fn with_release_status(
        &mut self,
        controller: &PriorityEfficiencyController,
        mut status: ProcessPrioritySnapshot,
    ) -> ProcessPrioritySnapshot {
        let mut failures = controller.process_priority_release_failures();
        let first = failures.next();
        self.release_error_reported = first.is_some();
        status.failed_processes = self.non_release_failures.count
            + self.guarded_access_denials.len()
            + usize::from(self.release_error_reported)
            + failures.count();
        status.last_error = first
            .map(|failure| {
                format!(
                    "Restore {} {} ({}): {}",
                    failure.property, failure.process_name, failure.process_id, failure.error,
                )
            })
            .or_else(|| self.non_release_failures.last_error.clone())
            .or_else(|| self.guarded_access_denials.values().next().cloned());
        status
    }

    fn disabled_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> ProcessPrioritySnapshot {
        self.record_policy_release(
            controller.release_all_priority_policy(ControlOwner::ProcessPriority),
            action_log,
            reason,
        );
        self.failure_suppression.clear();
        self.guarded_access_denials.clear();
        self.with_release_status(controller, ProcessPrioritySnapshot::default())
    }

    fn pause_for_unknown_focus(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        self.paused_snapshot(controller, action_log, "foreground app is unknown", None)
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = ProcessPriorityFailures::default();
        ProcessPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, "power source is unknown", None)
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        reason: &str,
        observation_error: Option<String>,
    ) -> ProcessPrioritySnapshot {
        self.record_policy_release(
            controller.release_all_priority_policy(ControlOwner::ProcessPriority),
            action_log,
            reason,
        );
        self.non_release_failures.last_error = observation_error;
        self.guarded_access_denials.clear();
        self.with_release_status(
            controller,
            ProcessPrioritySnapshot {
                enabled: true,
                observation_paused: true,
                ..Default::default()
            },
        )
    }

    fn record_policy_release(
        &mut self,
        summary: PriorityEfficiencyReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
    ) {
        Self::record_restoration(action_log, summary.restored_processes, reason);
        for failure in summary.failures {
            if !matches!(failure.error, ProcessControlError::AccessDenied(_))
                || !is_process_guard_override_path(Path::new(&failure.executable_path))
            {
                self.failure_suppression
                    .record_process_failure(&failure.executable_path);
            }
            action_log.record(
                ActionLogFeature::ProcessPriority,
                Some(failure.process_id),
                failure.process_name,
                ActionLogResult::Failed,
                failure.error.to_string(),
            );
        }
    }

    fn record_restoration(action_log: &mut ActionLog, restored: usize, reason: &str) {
        if restored > 0 {
            action_log.record(
                ActionLogFeature::ProcessPriority,
                None,
                "",
                ActionLogResult::Restored,
                format!("Restored process priority for {restored} process(es): {reason}."),
            );
        }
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
                ActionLogFeature::ProcessPriority,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying Process Priority after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }
        true
    }
}

#[derive(Default)]
struct ProcessPriorityFailures {
    count: usize,
    last_error: Option<String>,
}

impl ProcessPriorityFailures {
    fn record(
        &mut self,
        process_id: u32,
        process_name: &str,
        error: ProcessControlError,
        action_log: &mut ActionLog,
    ) {
        let message = error.to_string();
        if self.last_error.is_none() {
            self.last_error = Some(format!("Apply {process_name} ({process_id}): {message}"));
        }
        self.count += 1;
        action_log.record(
            ActionLogFeature::ProcessPriority,
            Some(process_id),
            process_name.to_owned(),
            ActionLogResult::Failed,
            message,
        );
    }
}

fn process_priority_target_key(target: &ProcessPriorityTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
}

fn priority_policy(
    settings: &ProcessPrioritySettings,
    executable_path: &str,
    tier: PriorityProcessTier,
    guarded: bool,
    allow_default: bool,
) -> Option<(PriorityClassValue, PriorityClassPreservation)> {
    let custom_priority = settings.override_for(
        executable_path,
        tier == PriorityProcessTier::Foreground,
        tier == PriorityProcessTier::VisibleWindow,
    );
    let priority = match custom_priority {
        Some(priority) => priority?,
        None if guarded || !allow_default => return None,
        None => tier.select(
            settings.foreground_priority,
            settings.visible_window_priority,
            settings.background_priority,
        ),
    };
    let priority = PriorityClassValue::from_setting(priority)?;
    let preservation = if guarded {
        PriorityClassPreservation::Exact
    } else {
        priority_preservation(
            tier,
            settings.preserve_foreground_priority,
            settings.preserve_visible_window_priority,
            settings.preserve_background_priority,
        )
    };
    Some((priority, preservation))
}

fn priority_preservation(
    tier: PriorityProcessTier,
    preserve_foreground: bool,
    preserve_visible_window: bool,
    preserve_background: bool,
) -> PriorityClassPreservation {
    match tier {
        PriorityProcessTier::Foreground if preserve_foreground => {
            PriorityClassPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if preserve_visible_window => {
            PriorityClassPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if preserve_background => {
            PriorityClassPreservation::PreserveLower
        }
        _ => PriorityClassPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{PriorityChildProtectionSettings, ProcessExclusionRule, ProcessPrioritySetting},
        foreground::ProcessInfo,
    };

    #[test]
    fn priority_defaults_skip_guarded_processes_and_services() {
        let audiodg = r"C:\Windows\System32\audiodg.exe";
        let mut settings = ProcessPrioritySettings {
            background_priority: ProcessPrioritySetting::AboveNormal,
            ..Default::default()
        };
        let tier = PriorityProcessTier::Background;
        assert!(priority_policy(&settings, audiodg, tier, false, true).is_some());
        assert_eq!(priority_policy(&settings, audiodg, tier, true, true), None);
        assert_eq!(
            priority_policy(&settings, audiodg, tier, false, false),
            None
        );

        settings.exclusions.push(ProcessExclusionRule {
            executable_path: audiodg.to_owned(),
            process_background_priority: Some(ProcessPrioritySetting::High),
            ..Default::default()
        });
        assert_eq!(
            priority_policy(&settings, audiodg, tier, true, false)
                .map(|(priority, preservation)| (priority.setting(), preservation)),
            Some((
                ProcessPrioritySetting::High,
                PriorityClassPreservation::Exact,
            )),
        );
        assert_eq!(
            priority_policy(&settings, audiodg, tier, false, false)
                .map(|(priority, _)| priority.setting()),
            Some(ProcessPrioritySetting::High),
        );
        assert_eq!(
            priority_policy(&settings, r"C:\Apps\audiodg.exe", tier, true, true),
            None,
        );
        settings.exclusions[0].enabled = false;
        assert_eq!(priority_policy(&settings, audiodg, tier, true, true), None);
    }

    #[test]
    fn guarded_access_denial_stays_visible_until_the_process_instance_changes() {
        let windows = std::env::var_os("SystemRoot").expect("Windows system directory");
        let path = PathBuf::from(windows).join("System32").join("audiodg.exe");
        let settings = ProcessPrioritySettings {
            enabled: true,
            foreground_detection_enabled: false,
            visible_window_detection_enabled: false,
            exclusions: vec![ProcessExclusionRule {
                executable_path: path.to_string_lossy().into_owned(),
                process_background_priority: Some(ProcessPrioritySetting::High),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut process_guard = ProcessGuardSettings::default();
        process_guard.set_enabled("audiodg.exe", false);
        let mut process = ProcessInfo {
            id: u32::MAX,
            name: "audiodg.exe".to_owned(),
            creation_time: Some(1),
            image_path: Some(path.clone()),
            is_critical: Some(false),
            can_set_information: false,
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
        };
        let mut manager = ProcessPriorityManager::default();
        let mut controller = PriorityEfficiencyController::default();
        let mut log = ActionLog::new(8);
        let original = ProcessTargetKey::new(process.id, 1, &path);
        manager
            .guarded_access_denials
            .insert(original.clone(), "Cached access denial".to_owned());
        let mut update = |process| {
            manager.update(
                &mut controller,
                &settings,
                &process_guard,
                true,
                true,
                None,
                &mut CycleObservations::with_processes(vec![process]),
                &mut log,
            )
        };
        let denied = update(process.clone());
        assert_eq!(denied.failed_processes, 1);
        assert_eq!(denied.last_error.as_deref(), Some("Cached access denial"));
        process.creation_time = Some(2);
        let replacement = update(process);
        assert_eq!(
            replacement.failed_processes + replacement.skipped_processes,
            1
        );
        assert_ne!(
            replacement.last_error.as_deref(),
            Some("Cached access denial")
        );
        assert!(!manager.guarded_access_denials.contains_key(&original));
    }

    #[test]
    fn unverified_focus_pauses_only_focus_dependent_priority_policy() {
        let mut manager = ProcessPriorityManager::default();
        let mut controller = PriorityEfficiencyController::default();
        let mut log = ActionLog::new(8);
        let mut update = |settings: &ProcessPrioritySettings, processes| {
            let mut observations = CycleObservations::with_processes(processes);
            manager.update(
                &mut controller,
                settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                Some(std::process::id()),
                &mut observations,
                &mut log,
            )
        };
        let mut settings = ProcessPrioritySettings {
            enabled: true,
            child_protection: PriorityChildProtectionSettings {
                focused_app_children: false,
                visible_window_app_children: false,
            },
            ..Default::default()
        };
        assert!(update(&settings, vec![]).observation_paused);

        settings.foreground_detection_enabled = false;
        settings.child_protection.focused_app_children = true;
        assert!(!update(&settings, vec![]).observation_paused);

        settings.foreground_detection_enabled = true;
        settings.background_priority = settings.foreground_priority;
        let path = r"C:\Apps\helper.exe";
        let helper = ProcessInfo {
            id: u32::MAX,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "helper.exe".to_owned(),
            image_path: Some(path.into()),
        };
        assert!(update(&settings, vec![helper.clone()]).observation_paused);
        settings.child_protection.focused_app_children = false;
        assert!(!update(&settings, vec![helper.clone()]).observation_paused);

        settings.exclusions.push(ProcessExclusionRule {
            executable_path: path.to_owned(),
            process_foreground_priority: Some(ProcessPrioritySetting::AboveNormal),
            ..Default::default()
        });
        assert!(update(&settings, vec![helper]).observation_paused);
        assert!(log.entries().is_empty());
    }

    #[test]
    fn child_protection_omits_background_rules_and_keeps_direct_window_policy() {
        // Nonexistent PIDs keep the fixture independent of live process metadata and control.
        let app_id = u32::MAX - 1;
        let child_id = u32::MAX;
        let app = ProcessInfo {
            id: app_id,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: false,
            name: "app.exe".to_owned(),
            image_path: Some(r"C:\Apps\app.exe".into()),
        };
        let child_path = r"C:\Apps\helper.exe";
        let child = ProcessInfo {
            id: child_id,
            creation_time: Some(2),
            parent_id: Some(app_id),
            can_set_information: true,
            name: "helper.exe".to_owned(),
            image_path: Some(child_path.into()),
            ..app.clone()
        };
        for (
            focus,
            window_owner,
            focused_app_children,
            visible_window_app_children,
            expected_attempts,
        ) in [
            (true, None, false, true, 1),
            (true, None, true, false, 0),
            (false, Some(app_id), true, false, 1),
            (false, Some(app_id), false, true, 0),
            (true, Some(child_id), true, true, 1),
        ] {
            let mut observations =
                CycleObservations::with_processes(vec![app.clone(), child.clone()])
                    .with_visible_windows(window_owner.into_iter().collect());
            let settings = ProcessPrioritySettings {
                enabled: true,
                foreground_detection_enabled: focus,
                visible_window_detection_enabled: window_owner.is_some(),
                child_protection: PriorityChildProtectionSettings {
                    focused_app_children,
                    visible_window_app_children,
                },
                background_priority: ProcessPrioritySetting::Default,
                exclusions: vec![ProcessExclusionRule {
                    executable_path: child_path.to_owned(),
                    process_visible_window_priority: Some(ProcessPrioritySetting::Idle),
                    process_background_priority: Some(ProcessPrioritySetting::Idle),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let status = ProcessPriorityManager::default().update(
                &mut PriorityEfficiencyController::default(),
                &settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                focus.then_some(app_id),
                &mut observations,
                &mut ActionLog::new(8),
            );
            assert!(!status.observation_paused);
            assert_eq!(
                status.skipped_processes + status.failed_processes,
                expected_attempts
            );
        }
    }

    #[test]
    fn repeated_failures_emit_one_process_priority_auto_exclusion_and_success_resets_it() {
        let mut manager = ProcessPriorityManager::default();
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
        assert_eq!(log.entries()[0].feature, ActionLogFeature::ProcessPriority);

        manager.failure_suppression.clear_process_failure(path);
        auto_excluded.clear();
        assert!(!manager.is_process_suppressed(42, "app.exe", path, &mut log, &mut auto_excluded,));
    }
}
