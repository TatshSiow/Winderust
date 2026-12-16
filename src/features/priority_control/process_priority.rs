use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{
        is_process_guard_override_path, normalize_path_slashes, ProcessGuardSettings,
        ProcessPrioritySettings,
    },
    control::{
        priority_efficiency::{
            PriorityClassClaim, PriorityClassPreservation, PriorityClassValue,
            PriorityEfficiencyController, PriorityEfficiencyReleaseSummary, ProcessPriorityResults,
            ProcessPropertyApplyOutcome,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    foreground::process_list::verified_process_executable_path,
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::{
    classification::PriorityClassifier,
    failures::{check_process_suppression, retain_active_paths, PriorityFailures},
    PriorityProcessTier,
};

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
    non_release_failures: PriorityFailures,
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

impl ProcessPriorityTarget {
    fn claim(&self, process_guard: &ProcessGuardSettings) -> PriorityClassClaim {
        let target = ProcessControlTarget::automatic(
            self.process_id,
            self.process_name.clone(),
            PathBuf::from(&self.executable_path),
            self.creation_time,
        );
        PriorityClassClaim {
            target: target.with_process_guard(process_guard),
            owner: ControlOwner::ProcessPriority,
            priority: self.priority,
            preservation: self.preservation,
        }
    }
}

pub(crate) enum ProcessPriorityPlan {
    Ready(ProcessPriorityTargets),
    Disabled(&'static str),
    Paused(&'static str, Option<String>),
    WaitingForPowerSource,
}

pub(crate) struct ProcessPriorityTargets {
    targets: Vec<ProcessPriorityTarget>,
    active_targets: BTreeSet<ProcessTargetKey>,
    scanned_processes: usize,
}

pub(crate) struct ProcessPriorityHandoff<'a> {
    pub(crate) manager: &'a ProcessPriorityManager,
    pub(crate) plan: &'a ProcessPriorityPlan,
    pub(crate) results: &'a mut ProcessPriorityResults,
}

impl ProcessPriorityHandoff<'_> {
    pub(crate) fn for_scheduled_update(self, active: bool) -> Option<Self> {
        // A recovery block can leave a configured plan inactive. Do not authorize
        // an early replacement in that case. Empty plans can still withdraw.
        let can_replace = matches!(self.plan, ProcessPriorityPlan::Ready(plan) if !plan.active_targets.is_empty());
        (active || !can_replace).then_some(self)
    }

    pub(super) fn release_efficiency_mode(
        self,
        controller: &mut PriorityEfficiencyController,
        active_targets: &BTreeSet<ProcessTargetKey>,
        replacement: Option<(&ProcessGuardSettings, bool)>,
    ) -> PriorityEfficiencyReleaseSummary {
        let Self {
            manager,
            plan,
            results,
        } = self;
        let plan = match plan {
            ProcessPriorityPlan::Ready(plan) => Some(plan),
            _ => None,
        };
        let empty = BTreeSet::new();
        let mut candidates = None;
        controller.release_efficiency_policy_except_with_process_priority(
            active_targets,
            plan.map_or(&empty, |plan| &plan.active_targets),
            |key, _| {
                let (process_guard, _) = replacement?;
                let plan = plan?;
                let target = candidates
                    .get_or_insert_with(|| plan.handoff_candidates())
                    .get(&key.id)?;
                if manager.guarded_access_denials.contains_key(key)
                    || manager
                        .failure_suppression
                        .is_key_suppressed(normalize_path_slashes(&target.executable_path).as_ref())
                {
                    return None;
                }
                Some(target.claim(process_guard))
            },
            results,
            replacement.is_some_and(|(_, allow_cross_session)| allow_cross_session),
        )
    }
}

impl ProcessPriorityTargets {
    fn new(targets: Vec<ProcessPriorityTarget>, scanned_processes: usize) -> Self {
        let active_targets = targets.iter().map(process_priority_target_key).collect();
        Self {
            targets,
            active_targets,
            scanned_processes,
        }
    }

    fn handoff_candidates(&self) -> BTreeMap<u32, &ProcessPriorityTarget> {
        // A later sibling must still see the first target's path suppression outcome.
        // The controller verifies the full identity before using a PID match.
        let mut paths = BTreeSet::new();
        self.targets
            .iter()
            .filter(|target| paths.insert(normalize_path_slashes(&target.executable_path)))
            .map(|target| (target.process_id, target))
            .collect()
    }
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
        let plan = Self::plan(
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
        );
        self.apply_plan(
            controller,
            plan,
            process_guard,
            allow_cross_session_process_control,
            action_log,
            ProcessPriorityResults::new(),
        )
    }

    pub(crate) fn plan(
        settings: &ProcessPrioritySettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        observations: &mut CycleObservations,
    ) -> ProcessPriorityPlan {
        if !automation_enabled {
            return ProcessPriorityPlan::Disabled("automation disabled");
        }
        if !settings.enabled {
            return ProcessPriorityPlan::Disabled("Process priority defaults disabled");
        }

        let requires_focus = settings.foreground_detection_enabled
            && (settings.child_protection.focused_app_children
                || settings.foreground_priority != settings.background_priority);
        if requires_focus && foreground_process_id.is_none() {
            return ProcessPriorityPlan::Paused("foreground app is unknown", None);
        }

        let current_process_id = std::process::id();
        let Some(current_session_id) = observations.current_session_id() else {
            return ProcessPriorityPlan::Paused("current Windows session is unknown", None);
        };

        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                return ProcessPriorityPlan::Paused("process list unavailable", Some(error));
            }
        };
        let foreground_executable_path = foreground_process_id
            .filter(|_| settings.foreground_detection_enabled)
            .and_then(|id| observations.foreground_path_in(&processes, id));
        let foreground_process_id =
            foreground_process_id.filter(|_| foreground_executable_path.is_some());
        let focus_unknown =
            settings.foreground_detection_enabled && foreground_process_id.is_none();
        if focus_unknown && requires_focus {
            return ProcessPriorityPlan::Paused("foreground app is unknown", None);
        }

        let scanned_processes = processes.len();
        let Ok(visible_processes) = observations
            .priority_visible_processes(&processes, settings.visible_window_detection_enabled)
        else {
            return ProcessPriorityPlan::Paused("visible windows are unavailable", None);
        };
        let mut classifier = PriorityClassifier::new(
            observations,
            &processes,
            foreground_process_id,
            foreground_executable_path.as_deref(),
            &visible_processes,
            settings.visible_window_detection_enabled,
            settings.child_protection,
        );
        let mut targets = Vec::new();
        let target_filter = super::PriorityTargetFilter::new(
            current_process_id,
            (!allow_cross_session_process_control).then_some(current_session_id),
            process_guard,
        );
        for (index, process) in processes.iter().enumerate() {
            let builtin_name = classifier.builtin_name(index, process);
            let guarded = builtin_name.is_some();
            if !target_filter.allows_with_live_session(
                process,
                process.can_set_information || guarded,
                || builtin_name,
            ) {
                continue;
            }
            let (Some(executable_path), Some(creation_time)) = (
                verified_process_executable_path(process),
                process.creation_time,
            ) else {
                continue;
            };
            if guarded && !process_guard.allows_listed_path(&executable_path) {
                continue;
            }
            let Some((tier, allow_default)) = classifier.classify(index, process, &executable_path)
            else {
                continue;
            };
            let Some(executable_path) = executable_path.to_str() else {
                continue;
            };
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
                return ProcessPriorityPlan::Paused("foreground app is unknown", None);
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

        ProcessPriorityPlan::Ready(ProcessPriorityTargets::new(targets, scanned_processes))
    }

    pub(crate) fn apply_plan(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        plan: ProcessPriorityPlan,
        process_guard: &ProcessGuardSettings,
        allow_cross_session_process_control: bool,
        action_log: &mut ActionLog,
        mut handoff_results: ProcessPriorityResults,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        let ProcessPriorityTargets {
            targets,
            active_targets,
            scanned_processes,
        } = match plan {
            ProcessPriorityPlan::Ready(targets) => targets,
            ProcessPriorityPlan::Disabled(reason) => {
                return self.disabled_snapshot(controller, action_log, reason);
            }
            ProcessPriorityPlan::Paused(reason, error) => {
                return self.paused_snapshot(controller, action_log, reason, error);
            }
            ProcessPriorityPlan::WaitingForPowerSource => {
                return self.pause_for_power_source(controller, action_log);
            }
        };
        retain_active_paths(
            &mut self.failure_suppression,
            targets.iter().map(|target| target.executable_path.as_str()),
        );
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
            let handoff = if handoff_results.is_empty() {
                None
            } else {
                handoff_results.remove(&process_priority_target_key(&target))
            };
            let guard_key = target.guarded.then(|| process_priority_target_key(&target));
            let outcome = match handoff {
                Some(outcome) => outcome,
                None => {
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
                    controller.apply_priority_claim(
                        target.claim(process_guard),
                        allow_cross_session_process_control,
                    )
                }
            };
            match outcome {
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
                    record_process_mutation_failure(
                        &mut self.failure_suppression,
                        &target.executable_path,
                        &error,
                    );
                    self.non_release_failures.record(
                        ActionLogFeature::ProcessPriority,
                        "Apply",
                        target.process_id,
                        &target.process_name,
                        error,
                        Some(action_log),
                    );
                }
            }
        }
        debug_assert!(handoff_results.is_empty());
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

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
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
                record_process_mutation_failure(
                    &mut self.failure_suppression,
                    &failure.executable_path,
                    &failure.error,
                );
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
        let suppression = check_process_suppression(
            &mut self.failure_suppression,
            ActionLogFeature::ProcessPriority,
            "Process Priority",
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
    let foreground = tier == PriorityProcessTier::Foreground;
    let visible_window = tier == PriorityProcessTier::VisibleWindow;
    let priority = match settings.override_for(
        executable_path,
        foreground,
        visible_window,
        &ExecutableObservations,
    ) {
        Some(Some(priority)) if guarded => {
            return Some((
                PriorityClassValue::from_setting(priority)?,
                PriorityClassPreservation::Exact,
            ));
        }
        Some(priority) => priority?,
        None if !allow_default => return None,
        None => tier.select(
            settings.foreground_priority,
            settings.visible_window_priority,
            settings.background_priority,
        ),
    };
    let priority = PriorityClassValue::from_setting(priority)?;
    let preservation = priority_preservation(
        tier,
        settings.preserve_foreground_priority,
        settings.preserve_visible_window_priority,
        settings.preserve_background_priority,
    );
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

    fn prepared_target(process_id: u32, path: &str) -> ProcessPriorityTarget {
        ProcessPriorityTarget {
            process_id,
            process_name: "test.exe".to_owned(),
            executable_path: path.to_owned(),
            creation_time: 10,
            priority: PriorityClassValue::AboveNormal,
            preservation: PriorityClassPreservation::Exact,
            guarded: false,
        }
    }

    #[test]
    fn handoff_only_precedes_apply_for_the_first_target_per_suppression_path() {
        let first = prepared_target(8, r"C:\Apps\test.exe");
        let sibling = prepared_target(3, "C:/Apps/test.exe");
        let other = prepared_target(5, r"C:\Other\test.exe");
        let targets = ProcessPriorityTargets::new(vec![first, sibling, other], 3);
        let candidates = targets.handoff_candidates();
        assert!(candidates.contains_key(&8));
        assert!(candidates.contains_key(&5));
        assert!(!candidates.contains_key(&3));
    }

    #[test]
    fn completed_handoff_is_reported_even_if_subsequent_suppression_is_present() {
        let path = r"C:\Apps\test.exe";
        let target = prepared_target(8, path);
        let results = ProcessPriorityResults::from([(
            process_priority_target_key(&target),
            Ok(ProcessPropertyApplyOutcome::Applied),
        )]);
        let mut manager = ProcessPriorityManager::default();
        manager.failure_suppression.suppress_process_failure(path);
        let mut action_log = ActionLog::new(8);
        let status = manager.apply_plan(
            &mut PriorityEfficiencyController::default(),
            ProcessPriorityPlan::Ready(ProcessPriorityTargets::new(vec![target], 1)),
            &ProcessGuardSettings::default(),
            true,
            &mut action_log,
            results,
        );
        assert_eq!(status.skipped_processes, 0);
        let entries = action_log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::ProcessPriority);
        assert_eq!(entries[0].result, ActionLogResult::Applied);
    }

    #[test]
    fn listed_priority_requires_default_eligibility_or_an_explicit_rule() {
        let path = r"C:\Windows\System32\audiodg.exe";
        let mut settings = ProcessPrioritySettings {
            background_priority: ProcessPrioritySetting::AboveNormal,
            preserve_background_priority: true,
            ..Default::default()
        };
        let tier = PriorityProcessTier::Background;
        assert_eq!(
            priority_policy(&settings, path, tier, true, true),
            Some((
                PriorityClassValue::AboveNormal,
                PriorityClassPreservation::PreserveLower
            ))
        );
        assert_eq!(priority_policy(&settings, path, tier, true, false), None);
        assert_eq!(priority_policy(&settings, path, tier, false, false), None);
        for selector in [
            crate::config::ExecutableSelector::from(path),
            crate::config::ExecutableSelector::from_name("AUDIODG.EXE").unwrap(),
            crate::config::ExecutableSelector::from_name("audio*.exe").unwrap(),
        ] {
            settings.exclusions = vec![ProcessExclusionRule {
                selector,
                process_background_priority: Some(ProcessPrioritySetting::High),
                ..Default::default()
            }];
            assert_eq!(
                priority_policy(&settings, path, tier, true, false),
                Some((PriorityClassValue::High, PriorityClassPreservation::Exact))
            );
            assert_eq!(
                priority_policy(&settings, path, tier, false, false),
                Some((
                    PriorityClassValue::High,
                    PriorityClassPreservation::PreserveLower
                ))
            );
            settings.exclusions[0].enabled = false;
            assert_eq!(priority_policy(&settings, path, tier, true, false), None);
        }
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
                selector: path.to_string_lossy().into_owned().into(),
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
            selector: path.to_owned().into(),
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
                    selector: child_path.to_owned().into(),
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
