use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{ProcessGuardSettings, ProcessPrioritySettings},
    control::{
        priority_efficiency::{
            PriorityClassClaim, PriorityEfficiencyController, PriorityEfficiencyPlatform,
            PriorityEfficiencyReleaseSummary, PriorityReplacement, ProcessPriorityResults,
            ProcessPropertyApplyOutcome,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    features::record_process_mutation_failure,
    rules::ExecutionFailureTracker,
    runtime::observations::CycleObservations,
};

use super::super::priority_failures::{check_process_suppression, PriorityFailures};
use crate::features::priority_control::{
    process_priority::{count_release_failure, handoff_candidates, select, ProcessPriorityTarget},
    retain_active_paths, Selection,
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

fn priority_claim(
    selected: &ProcessPriorityTarget,
    process_guard: &ProcessGuardSettings,
) -> PriorityClassClaim {
    let target = ProcessControlTarget::automatic(
        selected.process_id,
        selected.process_name.clone(),
        PathBuf::from(&selected.executable_path),
        selected.creation_time,
    );
    PriorityClassClaim {
        target: target.with_process_guard(process_guard),
        owner: ControlOwner::ProcessPriority,
        priority: selected.priority,
        preservation: selected.preservation,
    }
}

const POWER_SOURCE_UNKNOWN: &str = "power source is unknown";

pub(crate) struct ProcessPriorityPlan {
    selection: Selection<ProcessPriorityTarget>,
    active_targets: BTreeSet<ProcessTargetKey>,
    allow_replacement: bool,
}

impl ProcessPriorityPlan {
    pub(crate) fn waiting_for_power_source() -> Self {
        Self::new(Selection::Paused(POWER_SOURCE_UNKNOWN, None))
    }

    pub(crate) fn scheduled(mut self, active: bool) -> Self {
        // A blocked pass still supplies the withdrawal set. It cannot introduce
        // a new claim through an early Efficiency Mode handoff.
        self.allow_replacement = active;
        self
    }

    fn new(selection: Selection<ProcessPriorityTarget>) -> Self {
        let active_targets = match &selection {
            Selection::Ready { targets, .. } => {
                targets.iter().map(process_priority_target_key).collect()
            }
            _ => BTreeSet::new(),
        };
        Self {
            selection,
            active_targets,
            allow_replacement: true,
        }
    }
}

pub(crate) struct ProcessPriorityHandoff<'a> {
    pub(crate) manager: &'a ProcessPriorityManager,
    pub(crate) plan: &'a ProcessPriorityPlan,
    pub(crate) results: &'a mut ProcessPriorityResults,
}

impl ProcessPriorityHandoff<'_> {
    pub(super) fn release_efficiency_mode(
        self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        active_targets: &BTreeSet<ProcessTargetKey>,
        replacement: Option<(&ProcessGuardSettings, bool)>,
    ) -> PriorityEfficiencyReleaseSummary {
        let Self {
            manager,
            plan,
            results,
        } = self;
        let replacement = replacement.filter(|_| plan.allow_replacement);
        let mut candidates = None;
        controller.release_efficiency_policy_except_with_process_priority(
            active_targets,
            &plan.active_targets,
            |key, _| {
                let (process_guard, _) = replacement?;
                let Selection::Ready { targets, .. } = &plan.selection else {
                    return None;
                };
                let &(target, first) = candidates
                    .get_or_insert_with(|| handoff_candidates(targets))
                    .get(&key.id)?;
                let immediate = first
                    && target.may_handoff(
                        manager.guarded_access_denials.contains_key(key),
                        &manager.failure_suppression,
                    );
                let claim = priority_claim(target, process_guard);
                Some(if immediate {
                    PriorityReplacement::Immediate(claim)
                } else {
                    PriorityReplacement::AfterSuppressionCheck(claim)
                })
            },
            results,
            replacement.is_some_and(|(_, cross_session)| cross_session),
        )
    }
}

impl ProcessPriorityManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives shared observations and its controller"
    )]
    pub(crate) fn update(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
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
            &mut ProcessPriorityResults::default(),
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
        ProcessPriorityPlan::new(select(
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            observations,
        ))
    }

    pub(crate) fn apply_plan(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        plan: ProcessPriorityPlan,
        process_guard: &ProcessGuardSettings,
        allow_cross_session_process_control: bool,
        action_log: &mut ActionLog,
        handoff_results: &mut ProcessPriorityResults,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        let ProcessPriorityPlan {
            selection,
            active_targets,
            ..
        } = plan;
        let (targets, scanned_processes) = match selection {
            Selection::Ready {
                targets,
                scanned_processes,
            } => (targets, scanned_processes),
            Selection::Disabled(reason) => {
                return self.disabled_snapshot(controller, action_log, reason);
            }
            Selection::Paused(reason, error) => {
                return self.paused_snapshot(controller, action_log, reason, error);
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
            let key = (!handoff_results.is_empty()).then(|| process_priority_target_key(&target));
            let handoff = key
                .as_ref()
                .and_then(|key| handoff_results.completed.remove(key));
            let guard_key = target
                .denial_is_instance_scoped()
                .then(|| process_priority_target_key(&target));
            let outcome = match handoff {
                Some(outcome) => outcome,
                None => {
                    let guarded_denial = guard_key
                        .as_ref()
                        .is_some_and(|key| self.guarded_access_denials.contains_key(key));
                    let suppressed = !guarded_denial
                        && self.is_process_suppressed(
                            target.process_id,
                            &target.process_name,
                            &target.executable_path,
                            action_log,
                            &mut auto_excluded_processes,
                        );
                    skipped_processes += usize::from(suppressed);
                    let allowed = !guarded_denial && !suppressed;
                    if let Some(deferred) =
                        key.and_then(|key| handoff_results.deferred.remove(&key))
                    {
                        let Some(outcome) = controller.finish_deferred_priority(
                            deferred,
                            allowed,
                            handoff_results.release.get_or_insert_default(),
                        ) else {
                            continue;
                        };
                        outcome
                    } else if allowed {
                        controller.apply_priority_claim(
                            priority_claim(&target, process_guard),
                            allow_cross_session_process_control,
                        )
                    } else {
                        continue;
                    }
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
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
    ) -> bool {
        self.release_error_reported
            && controller
                .process_priority_release_failures()
                .next()
                .is_none()
    }

    pub(crate) fn report_release_retry(
        &mut self,
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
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
        controller: &PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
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
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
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
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
        action_log: &mut ActionLog,
    ) -> ProcessPrioritySnapshot {
        self.non_release_failures = PriorityFailures::default();
        ProcessPrioritySnapshot {
            waiting_for_power_source: true,
            ..self.paused_snapshot(controller, action_log, POWER_SOURCE_UNKNOWN, None)
        }
    }

    fn paused_snapshot(
        &mut self,
        controller: &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform>,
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
            if count_release_failure(
                matches!(failure.error, ProcessControlError::AccessDenied(_)),
                Path::new(&failure.executable_path),
            ) {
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

#[cfg(test)]
mod tests;
