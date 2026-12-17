use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use crate::features::cpu_control::cpu_limiter::{
    affinity::{blocked_status, Decision, ObservedProcess},
    has_affinity_rules, matching_rule,
};
use crate::process_values::cpu_limiter::{CpuLimiterAffinityStatus, CpuLimiterSnapshot};
use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{CpuLimiterSettings, ProcessGuardSettings},
    control::{
        cpu_allocation::{
            CpuAllocationApplyOutcome, CpuAllocationClaim, CpuAllocationCoordinator,
            CpuAllocationRequest, CpuSetInventory,
        },
        cpu_limiter::CpuLimiterController,
        process::{ControlOwner, ProcessControlTarget},
        suspension::SuspensionTarget,
    },
    foreground::{
        process_list::verified_process_executable_path, sample_process_resources,
        ProcessResourceSampling,
    },
    process_values::ProcessTargetKey,
    runtime::observations::CycleObservations,
};

pub(crate) struct AffinityLimiterCycle<'a> {
    pub(crate) settings: &'a CpuLimiterSettings,
    pub(crate) process_guard: &'a ProcessGuardSettings,
    pub(crate) enabled: bool,
    pub(crate) allow_cross_session_process_control: bool,
    pub(crate) duty_targets: Result<&'a BTreeSet<ProcessTargetKey>, &'a str>,
    pub(crate) duty_controller: Option<&'a CpuLimiterController>,
    pub(crate) observations: &'a mut CycleObservations,
}

#[derive(Default)]
pub(crate) struct AffinityLimiter {
    processes: BTreeMap<ProcessTargetKey, ObservedProcess>,
    release_pending: bool,
}

impl AffinityLimiter {
    pub(crate) fn update(
        &mut self,
        cycle: AffinityLimiterCycle<'_>,
        coordinator: &mut CpuAllocationCoordinator,
        log: &mut ActionLog,
        snapshot: &mut CpuLimiterSnapshot,
    ) {
        let mut active = BTreeSet::new();
        let mut statuses = Vec::new();
        let was_observing = !self.processes.is_empty();
        if cycle.enabled && has_affinity_rules(cycle.settings) {
            if let Err(error) = self.evaluate(
                cycle,
                coordinator,
                log,
                snapshot,
                &mut active,
                &mut statuses,
            ) {
                self.processes.clear();
                snapshot.last_error.get_or_insert(error);
            }
        } else {
            self.processes.clear();
        }
        if was_observing
            || !self.processes.is_empty()
            || self.release_pending
            || coordinator
                .policy_managed_processes(ControlOwner::CpuLimiter)
                .next()
                .is_some()
        {
            let release = coordinator.release_policy_except(ControlOwner::CpuLimiter, &active);
            for failure in release.failures {
                let error = failure.error.to_string();
                log.record(
                    ActionLogFeature::CpuLimiter,
                    Some(failure.process_id),
                    failure.process_name,
                    ActionLogResult::Failed,
                    format!("Affinity restoration pending: {error}"),
                );
                snapshot.last_error.get_or_insert(error);
            }
            if !release.restored_owners.is_empty() {
                log.record(
                    ActionLogFeature::CpuLimiter,
                    None,
                    "CPU Limiter",
                    ActionLogResult::Restored,
                    "Released the temporary processor affinity limit.",
                );
            }
        }
        self.release_pending = false;
        for identity in coordinator.policy_managed_processes(ControlOwner::CpuLimiter) {
            if !active.contains(&identity.key()) {
                self.release_pending = true;
                let path = identity.executable_path.to_string_lossy().into_owned();
                statuses.push((path.clone(), CpuLimiterAffinityStatus::RestorationPending));
                snapshot.restore_pending_apps.push(path);
            }
        }
        snapshot.release_pending |= self.release_pending;
        snapshot.limited_processes += active.len();
        statuses.sort_unstable();
        snapshot.active_affinity = statuses;
        snapshot.restore_pending_apps.sort_unstable();
        snapshot.restore_pending_apps.dedup();
        snapshot.failed_apps.sort_unstable();
        snapshot.failed_apps.dedup();
    }

    pub(crate) fn release_pending(&self) -> bool {
        self.release_pending
    }

    fn evaluate(
        &mut self,
        cycle: AffinityLimiterCycle<'_>,
        coordinator: &mut CpuAllocationCoordinator,
        log: &mut ActionLog,
        snapshot: &mut CpuLimiterSnapshot,
        active: &mut BTreeSet<ProcessTargetKey>,
        statuses: &mut Vec<(String, CpuLimiterAffinityStatus)>,
    ) -> Result<(), String> {
        use CpuLimiterAffinityStatus::{Active, Shadowed, Unavailable};

        let duty_targets = cycle.duty_targets.map_err(str::to_owned)?;
        let self_id = std::process::id();
        let session = if cycle.allow_cross_session_process_control {
            None
        } else {
            Some(
                cycle
                    .observations
                    .current_session_id()
                    .ok_or("CPU Limiter could not verify the current session.")?,
            )
        };
        let processes = cycle.observations.processes_with_paths()?;
        snapshot.scanned_processes = snapshot.scanned_processes.max(processes.len());
        let mut candidates = Vec::new();
        for process in processes.iter() {
            let (Some(created), Some(path)) = (
                process.creation_time,
                verified_process_executable_path(process),
            ) else {
                continue;
            };
            let Some(rule) = matching_rule(
                cycle.settings,
                &path,
                &crate::runtime::observations::ExecutableObservations,
            ) else {
                continue;
            };
            let Some(limit) = rule.affinity_limit.as_ref() else {
                continue;
            };
            let observed_path = path.to_string_lossy().into_owned();
            let target = ProcessControlTarget::automatic(
                process.id,
                process.name.clone(),
                path.into_owned(),
                created,
            )
            .with_process_guard(cycle.process_guard);
            if let Some(status) = blocked_status(
                duty_targets.contains(&target.key()),
                limit,
                process,
                self_id,
                session,
                cycle.process_guard,
            ) {
                statuses.push((observed_path, status));
                snapshot.skipped_processes += 1;
            } else {
                candidates.push((process, target, observed_path, limit));
            }
        }
        if candidates.is_empty() {
            self.processes.clear();
            return Ok(());
        }
        let topology = cycle.observations.cpu_topology();
        let Ok(topology) = topology else {
            for (_, _, path, _) in candidates {
                statuses.push((path, Unavailable));
            }
            return topology.map(|_| ());
        };
        let logical_processors = topology.processors().len();
        let samples = sample_process_resources(
            candidates.iter().map(|(process, _, _, _)| *process),
            ProcessResourceSampling::CpuOnly,
        );
        let mut previous = std::mem::take(&mut self.processes);
        let mut inventory = CpuSetInventory::default();
        for (process, target, path, limit) in candidates {
            let key = target.key();
            let mut observed = previous
                .remove(&key)
                .filter(|old| old.matches(limit))
                .unwrap_or_else(|| ObservedProcess::new(limit));
            let status = match samples
                .get(&process.id)
                .filter(|sample| Some(sample.creation_time) == process.creation_time)
            {
                Some(sample) => match observed.observe(sample.cpu, logical_processors) {
                    Decision::Wait(status) => status,
                    Decision::Claim(since) => {
                        let coverage = cycle
                            .duty_controller
                            .filter(|_| !duty_targets.is_empty())
                            .map(|controller| {
                                let suspension = SuspensionTarget {
                                    process: target.clone(),
                                    is_service_account: process.is_service_account,
                                };
                                controller.covers_target(
                                    &suspension,
                                    cycle.allow_cross_session_process_control,
                                )
                            })
                            .transpose();
                        let result = match coverage {
                            Ok(Some(true)) => Ok(CpuAllocationApplyOutcome::Shadowed),
                            Ok(_) => coordinator
                                .apply_policy_claim(
                                    &mut inventory,
                                    Ok(&topology),
                                    CpuAllocationClaim {
                                        target,
                                        owner: ControlOwner::CpuLimiter,
                                        request: CpuAllocationRequest::AffinityLimit {
                                            selection: limit.selection.clone(),
                                        },
                                        balancing_generation: None,
                                    },
                                    cycle.allow_cross_session_process_control,
                                )
                                .map_err(|error| error.to_string()),
                            Err(error) => Err(error),
                        };
                        let status = match result {
                            Ok(
                                CpuAllocationApplyOutcome::Applied
                                | CpuAllocationApplyOutcome::Unchanged,
                            ) => match coordinator.effective_affinity_limit_count(&key) {
                                Some(count) => {
                                    if matches!(result, Ok(CpuAllocationApplyOutcome::Applied)) {
                                        log.record(
                                                    ActionLogFeature::CpuLimiter,
                                                    Some(process.id),
                                                    &process.name,
                                                    ActionLogResult::Applied,
                                                    format!("Temporarily limited processor affinity to {count} logical processors."),
                                                );
                                    }
                                    active.insert(key.clone());
                                    Active(count)
                                }
                                None => Unavailable,
                            },
                            Ok(CpuAllocationApplyOutcome::Shadowed) => Shadowed,
                            Ok(CpuAllocationApplyOutcome::NoUsableTarget) => Unavailable,
                            Err(error) => {
                                log.record(
                                    ActionLogFeature::CpuLimiter,
                                    Some(process.id),
                                    &process.name,
                                    ActionLogResult::Failed,
                                    &error,
                                );
                                snapshot.last_error.get_or_insert(error);
                                snapshot.failed_processes += 1;
                                snapshot.failed_apps.push(path.clone());
                                Unavailable
                            }
                        };
                        observed.reconcile(since, sample.cpu.sampled_at, status);
                        status
                    }
                },
                None => observed.missing_sample(
                    coordinator.effective_affinity_limit_count(&key).is_some(),
                    Instant::now,
                ),
            };
            snapshot.tracked_processes += 1;
            self.processes.insert(key, observed);
            statuses.push((path, status));
        }
        Ok(())
    }
}
