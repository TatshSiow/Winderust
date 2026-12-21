//! Reconcile verified CPU placement requests through the shared coordinator.
use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{normalize_path_slashes, ProcessGuardSettings},
    control::{
        cpu_allocation::{
            CpuAllocationApplyError, CpuAllocationApplyOutcome, CpuAllocationClaim,
            CpuAllocationCoordinator, CpuAllocationPlatform, CpuAllocationReconciliationSummary,
            CpuAllocationReleaseSummary, CpuAllocationRequest, CpuSetInventory,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget},
    },
    cpu_topology::CpuTopology,
    features::cpu_control::cpu_allocation::{
        generation::{Generation, Retained, Role, ZoneHistory},
        CpuAllocationGeneration, CpuAllocationMode, CpuAllocationSnapshot, CpuAllocationTarget,
        ZoneAllocationFailure,
    },
    features::record_process_mutation_failure,
    process_values::ProcessTargetKey,
    rules::{
        execution_failure_suppression_threshold, ExecutionFailureTracker, ExecutionSuppression,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Instant,
};

pub(crate) struct CpuAllocationManager {
    failure_suppression: ExecutionFailureTracker,
    guarded_access_denials: BTreeMap<ProcessTargetKey, String>,
    action_log_feature: ActionLogFeature,
    zones: ZoneHistory,
}

impl CpuAllocationManager {
    pub(crate) fn invalidate_zone_generation(&mut self) {
        self.zones.invalidate();
    }

    pub(crate) fn with_action_log_feature(action_log_feature: ActionLogFeature) -> Self {
        Self {
            failure_suppression: ExecutionFailureTracker::default(),
            guarded_access_denials: BTreeMap::new(),
            action_log_feature,
            zones: ZoneHistory::default(),
        }
    }

    pub(crate) fn release_snapshot<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        reason: &str,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        let mut failures = CpuAllocationFailures::default();
        self.merge_release_summary(
            coordinator.release_all_policy(owner),
            owner,
            action_log,
            reason,
            &mut failures,
        );
        self.failure_suppression.clear();
        self.guarded_access_denials.clear();
        CpuAllocationSnapshot {
            failed_processes: failures.count,
            last_error: failures.last_error,
            ..Default::default()
        }
    }

    pub(crate) fn reconcile_empty_generation<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        scanned_processes: usize,
        action_log: &mut ActionLog,
    ) -> CpuAllocationGeneration {
        self.zones.clear();
        let mut snapshot = self.release_snapshot(
            coordinator,
            owner,
            "process no longer matches a CPU allocation rule",
            action_log,
        );
        snapshot.enabled = true;
        snapshot.scanned_processes = scanned_processes;
        CpuAllocationGeneration {
            snapshot,
            zone_counts: None,
            fallback_count: 0,
            zone_failure: ZoneAllocationFailure::Waiting,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one owner generation includes ordered zone roles and its independent fallback"
    )]
    pub(crate) fn reconcile_targets<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        topology: Result<&CpuTopology, &str>,
        owner: ControlOwner,
        process_guard: &ProcessGuardSettings,
        targets: Vec<CpuAllocationTarget>,
        episode_limit: Option<usize>,
        zones: Option<(Vec<CpuAllocationTarget>, Vec<CpuAllocationTarget>)>,
        scanned_processes: usize,
        allow_cross_session_process_control: bool,
        action_log: &mut ActionLog,
    ) -> CpuAllocationGeneration {
        let topology_summary = coordinator.reconcile_topology(topology);
        let topology_error = topology_summary
            .failures
            .first()
            .map(|failure| failure.error.to_string());
        let topology_releases = topology_summary.releases;
        record_cpu_allocation_reconciliation(
            CpuAllocationReconciliationSummary {
                applications: topology_summary.applications,
                failures: topology_summary.failures,
                ..Default::default()
            },
            action_log,
        );
        let (background, foreground) = zones.unwrap_or_default();
        let active_target_names = targets
            .iter()
            .chain(&background)
            .chain(&foreground)
            .map(|target| normalize_path_slashes(&target.executable_path).into_owned())
            .collect();
        self.failure_suppression.retain_keys(&active_target_names);
        let attempt_zones = self.zones.begin(
            &background,
            &foreground,
            &self.failure_suppression,
            Instant::now,
        );
        let mut inventory = CpuSetInventory::default();
        let desired_keys = targets
            .iter()
            .chain(&background)
            .chain(&foreground)
            .map(CpuAllocationTarget::key)
            .collect::<BTreeSet<_>>();
        self.guarded_access_denials
            .retain(|key, _| desired_keys.contains(key));
        let mut failures = CpuAllocationFailures {
            last_error: topology_error,
            ..Default::default()
        };
        self.merge_release_summary(
            topology_releases,
            owner,
            action_log,
            "saved CPU selection is unavailable",
            &mut failures,
        );
        let episode_cleanup_pending =
            if let Some(selected) = Generation::episode_targets(&targets, episode_limit) {
                let (release, pending) =
                    coordinator.release_adaptive_episode_placements_except(&selected);
                self.merge_release_summary(
                    release,
                    owner,
                    action_log,
                    "CPU Pressure Restraint episode ended",
                    &mut failures,
                );
                pending
            } else {
                false
            };
        let mut skipped_processes = 0;
        let mut auto_excluded_processes = BTreeSet::new();
        let fallback_label = if episode_limit.is_some() {
            "CPU Pressure Restraint processor placement"
        } else if owner == ControlOwner::AdaptiveEngine {
            "Limit Background Processors"
        } else {
            self.feature_label()
        };
        let mut unresolved_targets = BTreeSet::new();
        let mut apply = |target: CpuAllocationTarget, placement: Role| {
            let role = match placement {
                Role::Background => "Dynamic Resource Zones background",
                Role::Foreground => "Dynamic Resource Zones foreground",
                Role::Fallback | Role::Episode => fallback_label,
            };
            let episode = placement == Role::Episode;
            let episode_key = episode.then(|| target.key());
            let executable_path = PathBuf::from(&target.executable_path);
            let control_target = ProcessControlTarget::automatic(
                target.process_id,
                target.process_name.clone(),
                executable_path,
                target.creation_time,
            )
            .with_process_guard(process_guard);
            let allow_guard_exception = control_target.guard_disabled();
            let guarded_key = allow_guard_exception.then(|| target.key());
            if let Some(message) = guarded_key
                .as_ref()
                .and_then(|key| self.guarded_access_denials.get(key))
            {
                skipped_processes += 1;
                failures.last_error.get_or_insert_with(|| message.clone());
                return (false, false);
            }
            let mut effective = false;
            let selection_valid = topology.is_ok_and(|topology| {
                target.valid_selection(topology, owner == ControlOwner::AdaptiveEngine)
            });
            let suppression = if selection_valid {
                self.check_process_suppression(
                    target.process_id,
                    &target.process_name,
                    &target.executable_path,
                    action_log,
                )
            } else {
                ExecutionSuppression::default()
            };
            if suppression.suppressed {
                skipped_processes += 1;
                if suppression.newly_suppressed && !allow_guard_exception {
                    auto_excluded_processes.insert(target.executable_path);
                }
                self.zones.degraded(placement);
                let pending = episode_key.is_some_and(|key| {
                    self.release_failed_episode_placement(
                        coordinator,
                        &key,
                        action_log,
                        &mut failures,
                    )
                });
                return (false, pending);
            }

            let request = match target.mode {
                CpuAllocationMode::SoftCpuSets => CpuAllocationRequest::SoftCpuSets {
                    selection: target.selection.clone(),
                },
                CpuAllocationMode::HardAffinity => CpuAllocationRequest::HardAffinity {
                    selection: target.selection.clone(),
                },
                CpuAllocationMode::PreserveHardAffinity => {
                    CpuAllocationRequest::PreserveHardAffinity {
                        selection: target.selection.clone(),
                    }
                }
                CpuAllocationMode::ReduceAffinity {
                    processors_to_remove,
                    preserve_custom_affinity,
                } => CpuAllocationRequest::ReduceAffinity {
                    selection: target.selection.clone(),
                    processors_to_remove,
                    preserve_custom_affinity,
                },
            };
            let claim = CpuAllocationClaim {
                target: control_target,
                owner,
                request,
                balancing_generation: None,
            };
            let outcome = if episode {
                coordinator.apply_adaptive_episode_claim(
                    &mut inventory,
                    topology,
                    claim,
                    allow_cross_session_process_control,
                )
            } else {
                coordinator.apply_policy_claim(
                    &mut inventory,
                    topology,
                    claim,
                    allow_cross_session_process_control,
                )
            };
            match outcome {
                Ok(CpuAllocationApplyOutcome::Applied) => {
                    effective = true;
                    if self.zones.clears_failure(placement) {
                        self.clear_process_failure(&target.executable_path);
                    }
                    action_log.record(
                        self.action_log_feature,
                        Some(target.process_id),
                        target.process_name,
                        ActionLogResult::Applied,
                        match target.mode {
                            CpuAllocationMode::ReduceAffinity { processors_to_remove, .. } => {
                                format!("{role}: reduced the original affinity by up to {processors_to_remove} logical CPUs.")
                            }
                            _ => format!(
                                "{role}: allowed {} logical CPUs.",
                                target.selection.processors().len()
                            ),
                        },
                    );
                }
                Ok(CpuAllocationApplyOutcome::Unchanged) => {
                    effective = true;
                    if self.zones.clears_failure(placement) {
                        self.clear_process_failure(&target.executable_path);
                    }
                }
                Ok(
                    outcome @ (CpuAllocationApplyOutcome::Shadowed
                    | CpuAllocationApplyOutcome::NoUsableTarget),
                ) => {
                    self.zones
                        .rejected(placement, outcome == CpuAllocationApplyOutcome::Shadowed);
                    skipped_processes += 1;
                    if self.zones.clears_failure(placement) {
                        self.clear_process_failure(&target.executable_path);
                    }
                }
                Err(CpuAllocationApplyError::Target(ProcessControlError::ProcessExited)) => {
                    skipped_processes += 1;
                }
                Err(CpuAllocationApplyError::Target(ProcessControlError::AccessDenied(
                    message,
                ))) => {
                    self.zones.degraded(placement);
                    if placement.is_zone() {
                        failures.last_error = Some(message.clone());
                    }
                    skipped_processes += 1;
                    if let Some(key) = guarded_key {
                        failures.last_error.get_or_insert_with(|| message.clone());
                        self.guarded_access_denials.insert(key, message.clone());
                    } else {
                        self.failure_suppression
                            .suppress_process_failure(&target.executable_path);
                    }
                    action_log.record(
                        self.action_log_feature,
                        Some(target.process_id),
                        target.process_name,
                        ActionLogResult::Skipped,
                        message,
                    );
                }
                Err(CpuAllocationApplyError::Topology(error)) => {
                    unresolved_targets.insert(target.key());
                    self.zones.unavailable();
                    failures.last_error.get_or_insert_with(|| error.to_string());
                }
                Err(CpuAllocationApplyError::Discovery(error)) => {
                    self.zones.unavailable();
                    if failures.last_error.is_none() {
                        failures.count += 1;
                        failures.last_error = Some(error.to_string());
                    }
                }
                Err(CpuAllocationApplyError::Eligibility(error)) => {
                    skipped_processes += 1;
                    action_log.record(
                        self.action_log_feature,
                        Some(target.process_id),
                        target.process_name,
                        ActionLogResult::Skipped,
                        error.to_string(),
                    );
                }
                Err(CpuAllocationApplyError::Target(error)) => {
                    self.zones.degraded(placement);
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
                        self.action_log_feature,
                        action_log,
                    );
                }
            }
            let pending = !effective
                && episode_key.is_some_and(|key| {
                    self.release_failed_episode_placement(
                        coordinator,
                        &key,
                        action_log,
                        &mut failures,
                    )
                });
            (effective, pending)
        };
        let mut generation = Generation::new(
            background,
            foreground,
            targets,
            attempt_zones,
            episode_limit,
            episode_cleanup_pending,
        );
        while let Some((role, target)) = generation.next_target() {
            let key = target.key();
            let (effective, cleanup_pending) = apply(target, role);
            generation.record(role, key, effective, cleanup_pending);
        }
        let Retained {
            active: active_targets,
            zone_counts,
            fallback_count,
        } = generation.finish(inventory.failed(), desired_keys, &unresolved_targets);
        let zone_failure = self.zones.finish(
            attempt_zones,
            zone_counts.is_some(),
            &mut failures.last_error,
            Instant::now,
        );
        // One combined lifecycle: failed/obsolete foreground roles are released even when
        // the fallback keeps a background role. The coordinator retains failed cleanup.
        self.merge_release_summary(
            coordinator.release_policy_except(owner, &active_targets),
            owner,
            action_log,
            &format!("process no longer matches a {} rule", self.feature_label()),
            &mut failures,
        );

        CpuAllocationGeneration {
            snapshot: CpuAllocationSnapshot {
                enabled: true,
                observation_paused: false,
                waiting_for_power_source: false,
                scanned_processes,
                adjusted_processes: coordinator.policy_managed_process_count(owner),
                skipped_processes,
                failed_processes: failures.count,
                auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
                last_error: failures.last_error,
            },
            zone_counts,
            fallback_count,
            zone_failure,
        }
    }

    fn release_failed_episode_placement<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        key: &ProcessTargetKey,
        action_log: &mut ActionLog,
        failures: &mut CpuAllocationFailures,
    ) -> bool {
        let (release, pending) = coordinator.release_adaptive_episode_placement(key);
        self.merge_release_summary(
            release,
            ControlOwner::AdaptiveEngine,
            action_log,
            "CPU Pressure Restraint processor placement was unconfirmed",
            failures,
        );
        pending
    }

    fn merge_release_summary(
        &mut self,
        summary: CpuAllocationReleaseSummary,
        owner: ControlOwner,
        action_log: &mut ActionLog,
        reason: &str,
        failures: &mut CpuAllocationFailures,
    ) {
        record_cpu_allocation_restorations(summary.restored_owners, reason, action_log);
        for failure in summary.failures {
            let (action_log_feature, _) = cpu_allocation_action_log_context(failure.owner);
            let message = failure.error.to_string();
            if failure.owner == owner {
                failures.note(
                    "Restore",
                    failure.process_id,
                    &failure.process_name,
                    &message,
                );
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

    fn check_process_suppression(
        &mut self,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
    ) -> ExecutionSuppression {
        let suppression = self
            .failure_suppression
            .process_suppression(executable_path);
        if suppression.newly_suppressed {
            action_log.record(
                self.action_log_feature,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying {} after {} failed attempts.",
                    self.feature_label(),
                    execution_failure_suppression_threshold(),
                ),
            );
        }

        suppression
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

    fn feature_label(&self) -> &'static str {
        match self.action_log_feature {
            ActionLogFeature::CpuSetsSoft => "CPU Sets (Soft)",
            ActionLogFeature::ProcessorAffinityHard => "Processor Affinity (Hard)",
            _ => "CPU allocation",
        }
    }
}

pub(crate) fn record_cpu_allocation_restorations(
    restored_owners: Vec<ControlOwner>,
    reason: &str,
    action_log: &mut ActionLog,
) {
    let mut counts = BTreeMap::new();
    for owner in restored_owners {
        *counts.entry(owner).or_insert(0_usize) += 1;
    }
    for (owner, count) in counts {
        let (feature, _) = cpu_allocation_action_log_context(owner);
        action_log.record(
            feature,
            None,
            "",
            ActionLogResult::Restored,
            format!(
                "Restored {count} CPU allocation {}: {reason}.",
                if count == 1 { "property" } else { "properties" }
            ),
        );
    }
}

pub(crate) fn record_cpu_allocation_reconciliation(
    summary: CpuAllocationReconciliationSummary,
    action_log: &mut ActionLog,
) {
    for application in summary.applications {
        let (feature, _) = cpu_allocation_action_log_context(application.owner);
        action_log.record(
            feature,
            Some(application.process_id),
            application.process_name,
            ActionLogResult::Applied,
            format!(
                "Applied {} after CPU allocation precedence changed.",
                cpu_allocation_request_label(application.owner, application.request)
            ),
        );
    }
    for failure in summary.failures {
        let (feature, _) = cpu_allocation_action_log_context(failure.owner);
        action_log.record(
            feature,
            Some(failure.process_id),
            failure.process_name,
            ActionLogResult::Failed,
            failure.error.to_string(),
        );
    }
    record_cpu_allocation_restorations(
        summary.releases.restored_owners,
        "CPU allocation precedence changed",
        action_log,
    );
    for failure in summary.releases.failures {
        let (feature, _) = cpu_allocation_action_log_context(failure.owner);
        action_log.record(
            feature,
            Some(failure.process_id),
            failure.process_name,
            ActionLogResult::Failed,
            failure.error.to_string(),
        );
    }
}

pub(crate) fn cpu_allocation_action_log_context(
    owner: ControlOwner,
) -> (ActionLogFeature, &'static str) {
    match owner {
        ControlOwner::CpuSetsSoft => (ActionLogFeature::CpuSetsSoft, "CPU Sets (Soft)"),
        ControlOwner::ProcessorAffinityHard => (
            ActionLogFeature::ProcessorAffinityHard,
            "Processor Affinity (Hard)",
        ),
        ControlOwner::AdaptiveEngine => (ActionLogFeature::AdaptiveEngine, "Adaptive Engine"),
        ControlOwner::CpuLimiter => (ActionLogFeature::CpuLimiter, "CPU Limiter"),
        ControlOwner::InstanceBalancing => {
            (ActionLogFeature::InstanceBalancing, "Instance Balancing")
        }
        unsupported => {
            unreachable!("unsupported CPU allocation Action Log owner: {unsupported:?}")
        }
    }
}

impl Default for CpuAllocationManager {
    fn default() -> Self {
        Self::with_action_log_feature(ActionLogFeature::CpuSetsSoft)
    }
}

#[derive(Default)]
struct CpuAllocationFailures {
    count: usize,
    last_error: Option<String>,
}

impl CpuAllocationFailures {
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
        self.note(action, process_id, process_name, &message);
        action_log.record(
            action_log_feature,
            Some(process_id),
            process_name.to_owned(),
            ActionLogResult::Failed,
            message,
        );
    }

    fn note(&mut self, action: &str, process_id: u32, process_name: &str, message: &str) {
        self.last_error
            .get_or_insert_with(|| format!("{action} {process_name} ({process_id}): {message}"));
        self.count += 1;
    }
}

fn cpu_allocation_request_label(
    owner: ControlOwner,
    request: CpuAllocationRequest,
) -> &'static str {
    if owner == ControlOwner::InstanceBalancing {
        return "Instance Balancing";
    }
    match request {
        CpuAllocationRequest::SoftCpuSets { .. } => "CPU Sets (Soft)",
        CpuAllocationRequest::HardAffinity { .. }
        | CpuAllocationRequest::PreserveHardAffinity { .. } => "Processor Affinity (Hard)",
        CpuAllocationRequest::ReduceAffinity { .. } => "Reduce affinity (Hard)",
        CpuAllocationRequest::AffinityLimit { .. } => "CPU Limiter",
    }
}

#[cfg(test)]
mod tests;
