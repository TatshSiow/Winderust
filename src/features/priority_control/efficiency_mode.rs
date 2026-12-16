use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{EfficiencyModeSettings, ProcessGuardSettings},
    control::{
        priority_efficiency::{
            EfficiencyModeClaim, PriorityEfficiencyController, PriorityEfficiencyReleaseSummary,
            ProcessPropertyApplyOutcome,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    foreground::process_list::verified_process_executable_path,
    rules::{ExecutionFailureTracker, ExecutionSuppression},
    runtime::observations::CycleObservations,
};

use super::failures::{
    check_process_suppression, process_failure_message, retain_active_paths, PriorityFailures,
};
use super::{
    classification::PriorityClassifier, process_priority::ProcessPriorityHandoff,
    PriorityProcessTier,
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

struct EfficiencyModeTarget {
    process_id: u32,
    process_name: String,
    executable_path: String,
    creation_time: u64,
}

impl EfficiencyModeManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives shared observations and its state controller"
    )]
    pub(crate) fn update(
        &mut self,
        controller: &mut PriorityEfficiencyController,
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
        controller: &mut PriorityEfficiencyController,
        settings: &EfficiencyModeSettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
    ) -> EfficiencyModeSnapshot {
        if !automation_enabled {
            return self.disabled_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_automation_disabled",
            );
        }
        if !settings.enabled {
            return self.disabled_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_feature_disabled",
            );
        }
        let needs_foreground = settings.foreground_detection_enabled;
        let needs_visible_windows = settings.visible_window_detection_enabled;
        if needs_foreground && foreground_process_id.is_none() {
            return self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unknown_foreground",
                None,
            );
        }

        if needs_visible_windows && observations.visible_window_process_ids().is_err() {
            return self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unavailable_windows",
                None,
            );
        }

        let current_process_id = std::process::id();
        let Some(current_session_id) = observations.current_session_id() else {
            return self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unknown_session",
                None,
            );
        };
        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                return self.paused_snapshot(
                    controller,
                    action_log,
                    process_priority,
                    "efficiency_mode.release_reason_unavailable_processes",
                    Some(error),
                );
            }
        };

        let scanned_processes = processes.len();
        let foreground_process_id = foreground_process_id.filter(|_| needs_foreground);
        let foreground_executable_path =
            foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
        if needs_foreground && foreground_executable_path.is_none() {
            return self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unknown_foreground",
                None,
            );
        }
        let Ok(visible_processes) =
            observations.priority_visible_processes(&processes, needs_visible_windows)
        else {
            return self.paused_snapshot(
                controller,
                action_log,
                process_priority,
                "efficiency_mode.release_reason_unavailable_windows",
                None,
            );
        };
        let mut classifier = PriorityClassifier::new(
            observations,
            &processes,
            foreground_process_id,
            foreground_executable_path.as_deref(),
            &visible_processes,
            needs_visible_windows,
            settings.child_protection,
        );
        let target_filter = super::PriorityTargetFilter::new(
            current_process_id,
            (!allow_cross_session_process_control).then_some(current_session_id),
            process_guard,
        );
        let targets = processes
            .iter()
            .enumerate()
            .filter_map(|(index, process)| {
                if !target_filter
                    .allows_set_information(process, || classifier.builtin_name(index, process))
                {
                    return None;
                }
                let executable_path = verified_process_executable_path(process)?;
                let path = executable_path.to_str()?;
                let creation_time = process.creation_time?;
                let (tier, allow_default) =
                    classifier.classify(index, process, &executable_path)?;
                if !efficiency_mode_enabled_for(
                    settings,
                    path,
                    tier == PriorityProcessTier::Foreground,
                    !allow_default,
                    || tier == PriorityProcessTier::VisibleWindow,
                ) {
                    return None;
                }
                Some(EfficiencyModeTarget {
                    process_id: process.id,
                    process_name: process.name.clone(),
                    executable_path: path.to_owned(),
                    creation_time,
                })
            })
            .collect::<Vec<_>>();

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
        controller: &mut PriorityEfficiencyController,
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

    fn disabled_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        process_priority: Option<ProcessPriorityHandoff<'_>>,
        reason_key: &str,
    ) -> EfficiencyModeSnapshot {
        self.non_release_failures = EfficiencyModeFailures::default();
        let release = match process_priority {
            Some(handoff) => handoff.release_efficiency_mode(controller, &BTreeSet::new(), None),
            None => controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode),
        };
        self.record_policy_release(release, action_log, reason_key);
        self.failure_suppression.clear();
        self.with_release_status(controller, EfficiencyModeSnapshot::default())
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController,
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
        let release = match process_priority {
            Some(handoff) => handoff.release_efficiency_mode(controller, &BTreeSet::new(), None),
            None => controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode),
        };
        self.record_policy_release(release, action_log, reason_key);
        let status = EfficiencyModeSnapshot {
            enabled: true,
            observation_paused: true,
            ..Default::default()
        };
        self.with_release_status(controller, status)
    }

    pub(crate) fn reported_release_is_resolved(
        &self,
        controller: &PriorityEfficiencyController,
    ) -> bool {
        self.release_error_reported
            && controller
                .efficiency_mode_release_failures()
                .next()
                .is_none()
    }

    pub(crate) fn with_release_status(
        &mut self,
        controller: &PriorityEfficiencyController,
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

fn ignore_timer_resolution_allowed(
    process_id: u32,
    active_audio_process_ids: Option<&BTreeSet<u32>>,
) -> bool {
    active_audio_process_ids.is_some_and(|ids| !ids.contains(&process_id))
}

fn efficiency_mode_enabled_for(
    settings: &EfficiencyModeSettings,
    executable_path: &str,
    focus: bool,
    exclude_from_defaults: bool,
    visible_window: impl FnOnce() -> bool,
) -> bool {
    let focus = settings.foreground_detection_enabled && focus;
    let visible_window = !focus && settings.visible_window_detection_enabled && visible_window();
    let default_enabled = !exclude_from_defaults
        && if focus {
            settings.foreground_efficiency_mode
        } else if visible_window {
            settings.visible_window_efficiency_mode
        } else {
            settings.background_efficiency_mode
        };
    settings
        .custom_rule_for(executable_path, &ExecutableObservations)
        .map(|rule| rule.efficiency_mode_for(focus, visible_window, default_enabled))
        .unwrap_or(default_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        action_log::MUTATION_RECOVERY_BLOCKED,
        config::{
            is_builtin_process_excluded, ProcessRuleMode,
            MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
        },
        control::priority_efficiency::PriorityEfficiencyReleaseFailure,
    };

    #[test]
    fn release_log_coalesces_the_recovery_block_and_keeps_primary_failures() {
        let blocked = ProcessControlError::Recovery(MUTATION_RECOVERY_BLOCKED.to_owned());
        let failures = [
            (42, "Process Priority", blocked.clone()),
            (43, "Power Throttling", blocked),
            (
                43,
                "Power Throttling",
                ProcessControlError::AccessDenied("Access is denied.".to_owned()),
            ),
        ]
        .into_iter()
        .map(
            |(process_id, property, error)| PriorityEfficiencyReleaseFailure {
                process_id,
                process_name: "app.exe".to_owned(),
                executable_path: r"C:\Apps\app.exe".to_owned(),
                property,
                error,
            },
        )
        .collect();
        let mut log = ActionLog::default();
        EfficiencyModeManager::record_release_summary(
            PriorityEfficiencyReleaseSummary {
                restored_processes: 0,
                failures,
            },
            &mut log,
            "efficiency_mode.release_reason_feature_disabled",
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].reason, MUTATION_RECOVERY_BLOCKED);
        assert_eq!(entries[0].process_id, Some(42));
        assert_eq!(
            entries[1].reason,
            "Restore Power Throttling failed. Access is denied."
        );
        assert_eq!(
            log.summaries()[&ActionLogFeature::EfficiencyMode].failed_actions,
            3
        );
    }

    #[test]
    fn efficiency_mode_skips_audio_when_disabled_idle_or_suppressed() {
        let update =
            |automation_enabled, enabled, processes, manager: &mut EfficiencyModeManager| {
                let mut observations = CycleObservations::with_processes(processes)
                    .with_audio_source(|| panic!("a pass without claims must not read audio"));
                manager.update(
                    &mut PriorityEfficiencyController::default(),
                    &EfficiencyModeSettings {
                        enabled,
                        foreground_detection_enabled: false,
                        ..Default::default()
                    },
                    &ProcessGuardSettings::default(),
                    automation_enabled,
                    true,
                    None,
                    &mut observations,
                    &mut ActionLog::default(),
                )
            };
        let mut manager = EfficiencyModeManager::default();
        for (automation_enabled, enabled) in [(false, true), (true, false), (true, true)] {
            let snapshot = update(automation_enabled, enabled, Vec::new(), &mut manager);
            assert_eq!(snapshot.enabled, automation_enabled && enabled);
            assert!(!snapshot.observation_paused);
            assert_eq!(snapshot.scanned_processes, 0);
        }

        let path = r"C:\Apps\synthetic.exe";
        for _ in 0..MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD {
            manager.record_process_failure(path);
        }
        let snapshot = update(
            true,
            true,
            vec![crate::foreground::ProcessInfo {
                id: u32::MAX,
                name: "synthetic.exe".to_owned(),
                image_path: Some(path.into()),
                creation_time: Some(1),
                parent_id: None,
                session_id: Some(1),
                user_name: None,
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
            }],
            &mut manager,
        );
        assert_eq!(snapshot.skipped_processes, 1);
    }

    #[test]
    fn unverified_focused_executable_pauses_only_with_focus_detection() {
        let mut manager = EfficiencyModeManager::default();
        let mut controller = PriorityEfficiencyController::default();
        let mut observations = CycleObservations::with_processes(Vec::new());
        let mut action_log = ActionLog::default();
        let mut settings = EfficiencyModeSettings {
            enabled: true,
            foreground_detection_enabled: true,
            ..Default::default()
        };
        let mut update = |settings: &EfficiencyModeSettings| {
            manager.update(
                &mut controller,
                settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                Some(std::process::id()),
                &mut observations,
                &mut action_log,
            )
        };

        assert!(update(&settings).observation_paused);
        settings.foreground_detection_enabled = false;
        assert!(!update(&settings).observation_paused);
    }

    #[test]
    fn built_in_exclusions_protect_windows_shell_and_system_processes() {
        for name in [
            "EXPLORER.EXE",
            "SearchApp.exe",
            "SearchHost.exe",
            "SystemSettings.exe",
            "dwm.exe",
            "winlogon.exe",
        ] {
            assert!(is_builtin_process_excluded(name), "{name}");
        }
        assert!(!is_builtin_process_excluded("browser.exe"));
    }

    #[test]
    fn disabled_user_exclusions_do_not_exclude_processes() {
        let mut settings = EfficiencyModeSettings {
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: false,
                selector: "mouse.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Disabled,
                visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                background_efficiency_mode: ProcessRuleMode::Disabled,
            }],
            ..Default::default()
        };

        assert!(efficiency_mode_enabled_for(
            &settings,
            "mouse.exe",
            false,
            false,
            || false
        ));
        settings.custom_rules[0].enabled = true;
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "MOUSE.EXE",
            false,
            false,
            || false
        ));
    }

    #[test]
    fn custom_rule_prefers_focus_then_visible_window_then_background() {
        let mut settings = EfficiencyModeSettings {
            foreground_detection_enabled: true,
            visible_window_detection_enabled: true,
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: "app.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Enabled,
                visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                background_efficiency_mode: ProcessRuleMode::Enabled,
            }],
            ..Default::default()
        };

        assert!(efficiency_mode_enabled_for(
            &settings,
            "APP.EXE",
            true,
            false,
            || { panic!("Focus already decides which efficiency mode to use") }
        ));
        settings.foreground_detection_enabled = false;
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || true
        ));
        assert!(efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || false
        ));
    }

    #[test]
    fn custom_rule_default_inherits_global_layer() {
        let settings = EfficiencyModeSettings {
            foreground_detection_enabled: true,
            visible_window_detection_enabled: true,
            foreground_efficiency_mode: false,
            visible_window_efficiency_mode: true,
            custom_rules: vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: "app.exe".to_owned().into(),
                focus_efficiency_mode: ProcessRuleMode::Default,
                visible_window_efficiency_mode: ProcessRuleMode::Default,
                background_efficiency_mode: ProcessRuleMode::Default,
            }],
            ..Default::default()
        };

        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            true,
            false,
            || false
        ));
        assert!(efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            false,
            false,
            || true
        ));
        assert!(!efficiency_mode_enabled_for(
            &settings,
            "app.exe",
            false,
            true,
            || true
        ));
    }

    #[test]
    fn efficiency_mode_uses_the_saved_tier_for_an_eligible_listed_image() {
        let path = r"C:\Windows\System32\audiodg.exe";
        let mut settings = EfficiencyModeSettings {
            background_efficiency_mode: true,
            ..Default::default()
        };
        let policy = |settings: &EfficiencyModeSettings, exclude_from_defaults| {
            efficiency_mode_enabled_for(settings, path, false, exclude_from_defaults, || false)
        };
        assert!(policy(&settings, false));
        assert!(!policy(&settings, true));
        for value in ["AUDIODG.EXE", "audio*.exe"] {
            settings.custom_rules = vec![crate::config::EfficiencyModeRule {
                enabled: true,
                selector: crate::config::ExecutableSelector::from_name(value).unwrap(),
                background_efficiency_mode: ProcessRuleMode::Disabled,
                focus_efficiency_mode: ProcessRuleMode::Default,
                visible_window_efficiency_mode: ProcessRuleMode::Default,
            }];
            assert!(!policy(&settings, false));
            settings.custom_rules[0].background_efficiency_mode = ProcessRuleMode::Enabled;
            assert!(policy(&settings, true));
        }
    }

    #[test]
    fn process_failure_message_includes_action_name_pid_and_error() {
        assert_eq!(
            process_failure_message("Restore", 42, "browser.exe", "OpenProcess failed."),
            "Restore browser.exe (42): OpenProcess failed."
        );
    }

    #[test]
    fn repeated_failures_suppress_future_efficiency_attempts_once() {
        let mut manager = EfficiencyModeManager::default();
        let mut log = ActionLog::new(8);
        let executable_path = r"C:\Apps\app.exe";

        manager.record_process_failure(executable_path);
        manager.record_process_failure(executable_path);
        assert!(
            !manager
                .check_process_suppression(42, "app.exe", executable_path, &mut log)
                .suppressed
        );
        assert!(log.entries().is_empty());

        manager.record_process_failure(executable_path);
        assert!(
            manager
                .check_process_suppression(42, "app.exe", executable_path, &mut log)
                .suppressed
        );
        assert!(manager.is_process_suppressed(43, r"C:/Apps/app.exe", &mut log));

        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].process_name, "app.exe");
        assert_eq!(entries[0].result, ActionLogResult::Skipped);
    }

    #[test]
    fn first_suppression_reports_once() {
        let mut manager = EfficiencyModeManager::default();
        let mut log = ActionLog::new(8);

        manager.record_process_failure("app.exe");
        manager.record_process_failure("app.exe");
        manager.record_process_failure("app.exe");

        let first = manager.check_process_suppression(42, "app.exe", "app.exe", &mut log);
        let second = manager.check_process_suppression(42, "app.exe", "app.exe", &mut log);

        assert!(first.suppressed);
        assert!(first.newly_suppressed);
        assert!(second.suppressed);
        assert!(!second.newly_suppressed);
    }

    #[test]
    fn timer_ignore_guard_fails_closed_for_audio_detection() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let known = CycleObservations::default().with_audio_source(|| {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Ok(BTreeSet::from([42]))
        });
        let unavailable = CycleObservations::default().with_audio_source(|| {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Err("audio unavailable".to_owned())
        });

        assert_eq!(CALLS.load(Ordering::Relaxed), 0);
        assert!(!ignore_timer_resolution_allowed(
            42,
            known.active_audio_process_ids()
        ));
        assert!(ignore_timer_resolution_allowed(
            7,
            known.active_audio_process_ids()
        ));
        for _ in 0..2 {
            assert!(!ignore_timer_resolution_allowed(
                7,
                unavailable.active_audio_process_ids()
            ));
        }
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    }
}
