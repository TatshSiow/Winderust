use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{
        CpuAllocationRule, CpuAllocationSettings, ExecutableIdentity, ExecutableSelector,
        ProcessGuardSettings, UnresolvedRule,
    },
    control::{
        cpu_allocation::{
            CpuAllocationApplyError, CpuAllocationApplyOutcome, CpuAllocationClaim,
            CpuAllocationCoordinator, CpuAllocationPlatform, CpuAllocationReconciliationSummary,
            CpuAllocationReleaseSummary, CpuAllocationRequest, CpuSetInventory,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessTargetKey},
    },
    cpu_topology::{CpuSelection, CpuTopology, ProcessorId},
    features::priority_control::PriorityProcessTier,
    features::record_process_mutation_failure,
    foreground::{
        process_executable_path, process_failure_key, process_list::unicode_case_match,
        process_session_id,
    },
    rules::{
        execution_failure_suppression_threshold, ExecutionFailureTracker, ExecutionSuppression,
    },
    runtime::observations::CycleObservations,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuAllocationSnapshot {
    pub enabled: bool,
    pub(crate) observation_paused: bool,
    pub(crate) waiting_for_power_source: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}

pub(crate) struct CpuAllocationTarget {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) mode: CpuAllocationMode,
    pub(crate) selection: CpuSelection,
    pub(crate) creation_time: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalProcessorKind {
    Performance,
    Efficiency,
    Standard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalProcessorInfo {
    pub index: usize,
    pub core_index: usize,
    pub kind: LogicalProcessorKind,
    pub efficiency_class: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ZoneAllocationFailure {
    #[default]
    Waiting,
    Overridden,
    Unavailable,
    Degraded,
}

pub(crate) struct CpuAllocationGeneration {
    pub snapshot: CpuAllocationSnapshot,
    pub zone_counts: Option<(usize, usize)>,
    pub fallback_count: usize,
    pub zone_failure: ZoneAllocationFailure,
}

pub struct CpuAllocationManager {
    failure_suppression: ExecutionFailureTracker,
    guarded_access_denials: BTreeMap<ProcessTargetKey, String>,
    action_log_feature: ActionLogFeature,
    zone_generation: Vec<(ProcessTargetKey, CpuSelection)>,
    zone_retry_after: Option<Instant>,
    zone_error: Option<String>,
    zone_failure: ZoneAllocationFailure,
    status_after_release: Option<CpuAllocationSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuAllocationMode {
    SoftCpuSets,
    HardAffinity,
    PreserveHardAffinity,
    ReduceAffinity {
        processors_to_remove: u8,
        preserve_custom_affinity: bool,
    },
}

impl CpuAllocationManager {
    pub(crate) fn invalidate_zone_generation(&mut self) {
        self.zone_generation.clear();
        self.zone_retry_after = None;
        self.zone_error = None;
    }

    pub fn with_action_log_feature(action_log_feature: ActionLogFeature) -> Self {
        Self {
            failure_suppression: ExecutionFailureTracker::default(),
            guarded_access_denials: BTreeMap::new(),
            action_log_feature,
            zone_generation: Vec::new(),
            zone_retry_after: None,
            zone_error: None,
            zone_failure: ZoneAllocationFailure::Waiting,
            status_after_release: None,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the policy boundary receives the shared runtime observations and coordinator"
    )]
    pub fn update(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator,
        owner: ControlOwner,
        settings: &CpuAllocationSettings,
        soft_reservations: &[CpuAllocationRule],
        process_guard: &ProcessGuardSettings,
        allocation: (CpuAllocationMode, ActionLogFeature),
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        let (mode, action_log_feature) = allocation;
        self.action_log_feature = action_log_feature;
        self.status_after_release = None;
        if !automation_enabled {
            return self.disabled_snapshot(
                coordinator,
                owner,
                false,
                "automation disabled",
                action_log,
            );
        }

        if !settings.enabled {
            return self.disabled_snapshot(
                coordinator,
                owner,
                false,
                &format!("{} disabled", self.feature_label()),
                action_log,
            );
        }

        let enabled_process_names = enabled_rule_process_names(&settings.rules);
        let enabled_patterns = settings
            .rules
            .iter()
            .filter_map(|rule| match &rule.selector {
                ExecutableSelector::NamePattern {
                    executable_name_pattern,
                } if cpu_allocation_rule_is_active(rule) => Some(executable_name_pattern),
                _ => None,
            })
            .collect::<Vec<_>>();
        let unicode_process_names = enabled_process_names
            .iter()
            .map(String::as_str)
            .filter(|name| !name.is_ascii())
            .collect::<Vec<_>>();
        if enabled_process_names.is_empty() && enabled_patterns.is_empty() {
            let reason = format!("no {} rules configured", self.feature_label());
            return self.disabled_snapshot(coordinator, owner, true, &reason, action_log);
        }

        let (needs_foreground, needs_visible_windows) =
            cpu_allocation_observation_requirements(&settings.rules);
        let foreground_process_id = needs_foreground
            .then(|| observations.foreground_process_id())
            .flatten();
        if needs_foreground && foreground_process_id.is_none() {
            return self.paused_snapshot(
                coordinator,
                owner,
                "foreground app is unknown",
                None,
                action_log,
            );
        }

        let visible_window_process_ids = if needs_visible_windows {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                return self.paused_snapshot(
                    coordinator,
                    owner,
                    "visible windows are unavailable",
                    None,
                    action_log,
                );
            };
            Some(process_ids)
        } else {
            None
        };

        let current_process_id = std::process::id();
        let Some(current_session_id) = observations.current_session_id() else {
            return self.paused_snapshot(
                coordinator,
                owner,
                "current Windows session is unknown",
                None,
                action_log,
            );
        };

        let processes = match observations.processes() {
            Ok(processes) => processes,
            Err(err) => {
                return self.paused_snapshot(
                    coordinator,
                    owner,
                    "process list unavailable",
                    Some(err),
                    action_log,
                );
            }
        };

        let foreground_executable_path =
            foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
        if needs_foreground && foreground_executable_path.is_none() {
            return self.paused_snapshot(
                coordinator,
                owner,
                "foreground app is unknown",
                None,
                action_log,
            );
        }
        let scanned_processes = processes.len();
        let visible_processes = visible_window_process_ids
            .map(|owners| observations.visible_apps_for_owners(&processes, owners));
        let mut targets = Vec::new();
        for (index, process) in processes.iter().enumerate() {
            let allow_guard_exception = !process_guard.is_enabled(&process.name);
            if process.id == 0
                || process.is_critical != Some(false)
                || process.id == current_process_id
                || process_guard.excludes(&process.name)
                || (!process.can_set_information && !allow_guard_exception)
                || (!process_name_may_match(
                    &enabled_process_names,
                    &unicode_process_names,
                    &process.name,
                ) && !enabled_patterns
                    .iter()
                    .any(|pattern| pattern.matches(&process.name, &ExecutableObservations)))
            {
                continue;
            }

            if !allow_cross_session_process_control
                && process_session_id(process.id) != Some(current_session_id)
            {
                continue;
            }

            let Some(executable_path) = process_executable_path(process) else {
                continue;
            };
            if soft_reservations.iter().any(|rule| {
                rule.selector
                    .try_matches_path(&executable_path, &ExecutableObservations)
                    != Some(false)
            }) {
                continue;
            }
            if allow_guard_exception && !process_guard.allows_listed_path(&executable_path) {
                continue;
            }
            let Some(creation_time) = process.creation_time else {
                continue;
            };

            if let Some(rule) = matching_rule(&settings.rules, &executable_path) {
                let (foreground, visible_window) = observations.process_window_flags(
                    index,
                    process,
                    &executable_path,
                    foreground_process_id,
                    foreground_executable_path.as_deref(),
                    visible_processes.as_deref(),
                );
                let selection = cpu_allocation_rule_selection(rule, foreground, visible_window);
                if selection.is_empty() {
                    continue;
                }
                targets.push(CpuAllocationTarget {
                    process_id: process.id,
                    process_name: process.name.clone(),
                    executable_path: executable_path.to_string_lossy().into_owned(),
                    mode,
                    selection: selection.clone(),
                    creation_time,
                });
            }
        }

        if targets.is_empty() && !coordinator.needs_topology_observation() {
            return self
                .reconcile_empty_generation(coordinator, owner, scanned_processes, action_log)
                .snapshot;
        }

        let topology = observations.cpu_topology();
        self.reconcile_targets(
            coordinator,
            topology.as_deref().map_err(String::as_str),
            owner,
            process_guard,
            targets,
            None,
            None,
            scanned_processes,
            allow_cross_session_process_control,
            action_log,
        )
        .snapshot
    }

    pub(crate) fn clear_discovered_targets<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        reason: &str,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.disabled_snapshot(coordinator, owner, false, reason, action_log)
    }

    pub(crate) fn reconcile_empty_generation<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        scanned_processes: usize,
        action_log: &mut ActionLog,
    ) -> CpuAllocationGeneration {
        self.invalidate_zone_generation();
        self.zone_failure = ZoneAllocationFailure::Waiting;
        let mut snapshot = self.clear_discovered_targets(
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
            .map(|target| process_failure_key(&target.executable_path))
            .collect();
        self.failure_suppression.retain_keys(&active_target_names);
        let generation = background
            .iter()
            .chain(&foreground)
            .map(|target| (cpu_allocation_target_key(target), target.selection.clone()))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect::<Vec<_>>();
        if generation != self.zone_generation {
            self.zone_generation = generation;
            self.zone_retry_after = None;
            self.zone_error = None;
        }
        let attempt_zones = self
            .zone_retry_after
            .is_none_or(|deadline| Instant::now() >= deadline)
            && !foreground.iter().any(|target| {
                self.failure_suppression
                    .is_key_suppressed(&process_failure_key(&target.executable_path))
            });
        let mut inventory = CpuSetInventory::default();
        let desired_keys = targets
            .iter()
            .chain(&background)
            .chain(&foreground)
            .map(cpu_allocation_target_key)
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
        let episode_cleanup_pending = if let Some(limit) = episode_limit {
            let selected = targets
                .iter()
                .take(limit)
                .map(cpu_allocation_target_key)
                .collect::<BTreeSet<_>>();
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
        let mut zone_failure = self.zone_failure;
        if attempt_zones {
            zone_failure = ZoneAllocationFailure::Waiting;
        }
        let fallback_label = if episode_limit.is_some() {
            "CPU Pressure Restraint processor placement".to_owned()
        } else if owner == ControlOwner::AdaptiveEngine {
            "Limit Background Processors".to_owned()
        } else {
            self.feature_label().to_owned()
        };
        let mut unresolved_targets = BTreeSet::new();
        let mut apply = |target: CpuAllocationTarget, zone_role: Option<&str>| {
            let role = zone_role.unwrap_or(&fallback_label);
            let episode = episode_limit.is_some() && zone_role.is_none();
            let episode_key = episode.then(|| cpu_allocation_target_key(&target));
            let executable_path = PathBuf::from(&target.executable_path);
            let control_target = ProcessControlTarget::automatic(
                target.process_id,
                target.process_name.clone(),
                executable_path,
                target.creation_time,
            )
            .with_process_guard(process_guard);
            let allow_guard_exception = control_target.guard_disabled();
            let guarded_key = allow_guard_exception.then(|| cpu_allocation_target_key(&target));
            if let Some(message) = guarded_key
                .as_ref()
                .and_then(|key| self.guarded_access_denials.get(key))
            {
                skipped_processes += 1;
                failures.last_error.get_or_insert_with(|| message.clone());
                return (false, false);
            }
            let mut effective = false;
            let selection_valid = topology.is_ok_and(|topology| match target.mode {
                CpuAllocationMode::SoftCpuSets if owner != ControlOwner::AdaptiveEngine => {
                    target.selection.resolve_processors(topology).is_ok()
                }
                _ => target.selection.resolve_group_zero(topology).is_ok(),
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
                if zone_role.is_some() {
                    zone_failure = ZoneAllocationFailure::Degraded;
                }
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
                    if zone_role.is_some() || self.zone_generation.is_empty() {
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
                    if zone_role.is_some() || self.zone_generation.is_empty() {
                        self.clear_process_failure(&target.executable_path);
                    }
                }
                Ok(
                    outcome @ (CpuAllocationApplyOutcome::Shadowed
                    | CpuAllocationApplyOutcome::NoUsableTarget),
                ) => {
                    if zone_role.is_some() && zone_failure != ZoneAllocationFailure::Degraded {
                        zone_failure = if outcome == CpuAllocationApplyOutcome::Shadowed {
                            ZoneAllocationFailure::Overridden
                        } else {
                            ZoneAllocationFailure::Unavailable
                        };
                    }
                    skipped_processes += 1;
                    if zone_role.is_some() || self.zone_generation.is_empty() {
                        self.clear_process_failure(&target.executable_path);
                    }
                }
                Err(CpuAllocationApplyError::Target(ProcessControlError::ProcessExited)) => {
                    skipped_processes += 1;
                }
                Err(CpuAllocationApplyError::Target(ProcessControlError::AccessDenied(
                    message,
                ))) => {
                    if zone_role.is_some() {
                        zone_failure = ZoneAllocationFailure::Degraded;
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
                    unresolved_targets.insert(cpu_allocation_target_key(&target));
                    zone_failure = ZoneAllocationFailure::Unavailable;
                    failures.last_error.get_or_insert_with(|| error.to_string());
                }
                Err(CpuAllocationApplyError::Discovery(error)) => {
                    zone_failure = ZoneAllocationFailure::Unavailable;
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
                    if zone_role.is_some() {
                        zone_failure = ZoneAllocationFailure::Degraded;
                    }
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
        let mut active_targets = BTreeSet::new();
        let mut background_count = 0;
        for target in background.into_iter().filter(|_| attempt_zones) {
            let key = cpu_allocation_target_key(&target);
            if apply(target, Some("Dynamic Resource Zones background")).0 {
                background_count += 1;
                active_targets.insert(key);
            }
        }
        let expected_foreground = foreground.len();
        let mut foreground_count = 0;
        if background_count > 0 {
            for target in foreground {
                let key = cpu_allocation_target_key(&target);
                if apply(target, Some("Dynamic Resource Zones foreground")).0 {
                    foreground_count += 1;
                    active_targets.insert(key);
                }
            }
        }
        let zone_counts = (background_count > 0
            && expected_foreground > 0
            && foreground_count == expected_foreground)
            .then_some((foreground_count, background_count));
        let mut fallback_count = 0;
        if zone_counts.is_none() {
            active_targets.clear();
            for target in targets.into_iter().filter(|_| !episode_cleanup_pending) {
                let key = cpu_allocation_target_key(&target);
                let (applied, cleanup_pending) = apply(target, None);
                if applied || episode_limit.is_none() {
                    active_targets.insert(key);
                }
                fallback_count += usize::from(applied);
                if cleanup_pending || episode_limit == Some(fallback_count) {
                    break;
                }
            }
        }
        if inventory.failed() && episode_limit.is_none() {
            active_targets.extend(desired_keys);
        }
        active_targets.retain(|key| !unresolved_targets.contains(key));
        self.zone_failure = zone_failure;
        if !self.zone_generation.is_empty() && zone_counts.is_none() {
            if attempt_zones {
                self.zone_retry_after = Some(Instant::now() + Duration::from_secs(3));
                self.zone_error = failures.last_error.clone();
            } else if failures.last_error.is_none() {
                failures.last_error = self.zone_error.clone();
            }
        } else {
            self.zone_retry_after = None;
            self.zone_error = None;
        }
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

    pub(crate) fn pause_for_power_source<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.status_after_release = None;
        self.release_snapshot(
            coordinator,
            owner,
            CpuAllocationSnapshot {
                enabled: true,
                observation_paused: true,
                waiting_for_power_source: true,
                ..Default::default()
            },
            "Windows power source is unavailable",
            action_log,
        )
    }

    pub(crate) fn take_settled_release_status<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &CpuAllocationCoordinator<P>,
        owner: ControlOwner,
    ) -> Option<CpuAllocationSnapshot> {
        if self.status_after_release.is_some()
            && coordinator.policy_managed_process_count(owner) == 0
        {
            return self.status_after_release.take();
        }
        None
    }

    fn disabled_snapshot<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        enabled: bool,
        reason: &str,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.release_snapshot(
            coordinator,
            owner,
            CpuAllocationSnapshot {
                enabled,
                ..Default::default()
            },
            reason,
            action_log,
        )
    }

    fn paused_snapshot(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator,
        owner: ControlOwner,
        reason: &str,
        observation_error: Option<String>,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.release_snapshot(
            coordinator,
            owner,
            CpuAllocationSnapshot {
                enabled: true,
                observation_paused: true,
                last_error: observation_error,
                ..Default::default()
            },
            reason,
            action_log,
        )
    }

    fn release_snapshot<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        owner: ControlOwner,
        mut snapshot: CpuAllocationSnapshot,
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
        if let Some(error) = failures.last_error {
            if matches!(
                owner,
                ControlOwner::CpuSetsSoft | ControlOwner::ProcessorAffinityHard
            ) {
                // The release error takes precedence until this static owner has settled.
                self.status_after_release = Some(snapshot.clone());
            }
            snapshot.failed_processes = failures.count;
            snapshot.last_error = Some(error);
        }
        snapshot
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

fn cpu_allocation_target_key(target: &CpuAllocationTarget) -> ProcessTargetKey {
    ProcessTargetKey::new(
        target.process_id,
        target.creation_time,
        Path::new(&target.executable_path),
    )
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

pub(crate) fn contains_process(list: &[&[CpuAllocationRule]], executable_path: &str) -> bool {
    let executable_path = Path::new(executable_path);
    // Instance Balancing and Adaptive Engine must yield to a possible explicit allocation.
    list.iter().any(|rules| {
        !matches!(
            resolve_rule(rules, executable_path, &ExecutableObservations),
            Ok(None)
        )
    })
}

pub(crate) fn hard_target_reserved_by_soft(
    rules: &[CpuAllocationRule],
    target: &ExecutableSelector,
) -> bool {
    rules.iter().any(|rule| match target.exact_path() {
        Some(path) => rule
            .selector
            .matches_path(Path::new(path.trim_start()), &ExecutableObservations),
        None => rule.selector.same_target(target, &ExecutableObservations),
    })
}

pub(crate) fn zone_domain_supported(groups: u16, processors: &[LogicalProcessorInfo]) -> bool {
    groups == 1
        && processors.len() >= 2
        && processors.len() <= 64
        && logical_processor_mask(processors).count_ones() as usize == processors.len()
}

pub fn logical_processors() -> Vec<LogicalProcessorInfo> {
    logical_processors_from_topology().unwrap_or_else(fallback_logical_processors)
}

pub fn logical_processor_mask(processors: &[LogicalProcessorInfo]) -> u64 {
    processors
        .iter()
        .filter(|processor| processor.index < u64::BITS as usize)
        .map(|processor| 1_u64 << processor.index)
        .fold(0, |mask, bit| mask | bit)
}

pub fn logical_processor_kind_mask(
    processors: &[LogicalProcessorInfo],
    kind: LogicalProcessorKind,
) -> u64 {
    processors
        .iter()
        .filter(|processor| processor.kind == kind)
        .filter(|processor| processor.index < u64::BITS as usize)
        .map(|processor| 1_u64 << processor.index)
        .fold(0, |mask, bit| mask | bit)
}

pub fn logical_processor_no_smt_mask(processors: &[LogicalProcessorInfo]) -> u64 {
    let mut seen_cores = Vec::new();
    let mut mask = 0;
    for processor in processors {
        if seen_cores.contains(&processor.core_index) {
            continue;
        }
        seen_cores.push(processor.core_index);
        if processor.index < u64::BITS as usize {
            mask |= 1_u64 << processor.index;
        }
    }
    mask
}

pub(crate) fn processor_topology() -> Result<crate::cpu_topology::CpuTopology, String> {
    crate::platform::windows::cpu_allocation::topology::query()
        .map_err(|error| format!("CPU topology discovery failed: {error:?}"))
}

fn logical_processors_from_topology() -> Option<Vec<LogicalProcessorInfo>> {
    let topology = processor_topology().ok()?;
    let processors = logical_processors_for_group_zero(&topology);
    (!processors.is_empty()).then_some(processors)
}

pub(crate) fn logical_processors_for_group_zero(
    topology: &crate::cpu_topology::CpuTopology,
) -> Vec<LogicalProcessorInfo> {
    logical_processors_for_topology(topology)
        .into_iter()
        .filter_map(|(id, processor)| (id.group == 0).then_some(processor))
        .collect()
}

pub(crate) fn logical_processors_for_topology(
    topology: &crate::cpu_topology::CpuTopology,
) -> Vec<(ProcessorId, LogicalProcessorInfo)> {
    let cores = topology
        .processors()
        .iter()
        .map(|processor| processor.core)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(index, core)| (core, index))
        .collect::<BTreeMap<_, _>>();
    let minimum = topology
        .processors()
        .iter()
        .map(|processor| processor.efficiency_class)
        .min()
        .unwrap_or(0);
    let maximum = topology
        .processors()
        .iter()
        .map(|processor| processor.efficiency_class)
        .max()
        .unwrap_or(minimum);
    topology
        .processors()
        .iter()
        .map(|processor| {
            (
                processor.id,
                LogicalProcessorInfo {
                    index: usize::from(processor.id.number),
                    core_index: cores[&processor.core],
                    kind: processor_kind(processor.efficiency_class, minimum, maximum),
                    efficiency_class: processor.efficiency_class,
                },
            )
        })
        .collect()
}

fn fallback_logical_processors() -> Vec<LogicalProcessorInfo> {
    let count = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 64);

    (0..count)
        .map(|index| LogicalProcessorInfo {
            index,
            core_index: index,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        })
        .collect()
}

fn processor_kind(
    efficiency_class: u8,
    min_efficiency_class: u8,
    max_efficiency_class: u8,
) -> LogicalProcessorKind {
    if min_efficiency_class == max_efficiency_class {
        LogicalProcessorKind::Standard
    } else if efficiency_class == max_efficiency_class {
        LogicalProcessorKind::Performance
    } else if efficiency_class == min_efficiency_class {
        LogicalProcessorKind::Efficiency
    } else {
        LogicalProcessorKind::Standard
    }
}

fn enabled_rule_process_names(rules: &[CpuAllocationRule]) -> HashSet<String> {
    rules
        .iter()
        .filter(|rule| cpu_allocation_rule_is_active(rule))
        .filter_map(|rule| match &rule.selector {
            ExecutableSelector::ExactPath { executable_path } => {
                Path::new(executable_path.trim_start())
                    .file_name()
                    .and_then(|name| name.to_str())
            }
            ExecutableSelector::ExactName { executable_name } => Some(executable_name.as_str()),
            ExecutableSelector::NamePattern { .. } => None,
        })
        .map(str::to_ascii_lowercase)
        .collect()
}

fn process_name_may_match(
    names: &HashSet<String>,
    unicode_names: &[&str],
    process_name: &str,
) -> bool {
    // Catalog names already have lowercase ASCII characters.
    if names.contains(process_name) {
        return true;
    }
    if process_name.is_ascii() {
        unicode_names
            .iter()
            .any(|name| unicode_case_match(name, process_name))
    } else {
        names
            .iter()
            .any(|name| unicode_case_match(name, process_name))
    }
}

fn matching_rule<'a>(
    rules: &'a [CpuAllocationRule],
    executable_path: &Path,
) -> Option<&'a CpuAllocationRule> {
    resolve_rule(rules, executable_path, &ExecutableObservations)
        .ok()
        .flatten()
}

fn resolve_rule<'a>(
    rules: &'a [CpuAllocationRule],
    executable_path: &Path,
    identity: &impl ExecutableIdentity,
) -> Result<Option<&'a CpuAllocationRule>, UnresolvedRule> {
    // A disabled exact rule also preserves the per-path process guard exclusion.
    let selected = ExecutableSelector::select_rule(rules, executable_path, identity, |rule| {
        (rule.selector.exact_path().is_some() || cpu_allocation_rule_is_active(rule))
            .then_some(&rule.selector)
    })?;
    Ok(selected.filter(|rule| cpu_allocation_rule_is_active(rule)))
}

pub(crate) fn cpu_allocation_rule_is_active(rule: &CpuAllocationRule) -> bool {
    rule.enabled && rule.has_cpu_selection() && rule.selector.is_configured()
}

pub(crate) fn rule_needs_foreground(rule: &CpuAllocationRule) -> bool {
    cpu_allocation_rule_is_active(rule)
        && (rule.focus_selection != rule.visible_window_selection
            || rule.focus_selection != rule.background_selection)
}

fn cpu_allocation_observation_requirements(rules: &[CpuAllocationRule]) -> (bool, bool) {
    let mut needs_foreground = false;
    for rule in rules.iter().filter(|rule| rule_needs_foreground(rule)) {
        needs_foreground = true;
        if rule.visible_window_selection != rule.background_selection {
            return (true, true);
        }
    }
    (needs_foreground, false)
}

fn cpu_allocation_rule_selection(
    rule: &CpuAllocationRule,
    foreground: bool,
    visible_window: bool,
) -> &CpuSelection {
    PriorityProcessTier::from_flags(foreground, visible_window).select(
        &rule.focus_selection,
        &rule.visible_window_selection,
        &rule.background_selection,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::is_builtin_process_excluded;
    use crate::foreground::ProcessInfo;

    #[test]
    fn zoning_declines_unknown_multigroup_and_unrepresentable_domains() {
        let processors = (0..8)
            .map(|index| LogicalProcessorInfo {
                index,
                core_index: index,
                kind: LogicalProcessorKind::Standard,
                efficiency_class: 0,
            })
            .collect::<Vec<_>>();
        assert!(zone_domain_supported(1, &processors));
        for groups in [0, 2, 4] {
            assert!(!zone_domain_supported(groups, &processors));
        }
        assert!(!zone_domain_supported(1, &processors[..1]));
        let mut invalid = processors.clone();
        invalid[0].index = 64;
        assert!(!zone_domain_supported(1, &invalid));
        invalid[0].index = 1;
        assert!(!zone_domain_supported(1, &invalid));
    }

    #[test]
    fn rule_match_is_case_insensitive_and_ignores_disabled_or_empty_masks() {
        let rules = vec![
            CpuAllocationRule {
                enabled: false,
                selector: r"C:\Apps\Browser\browser.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(1),
                visible_window_selection: crate::cpu_topology::test_selection(1),
                background_selection: crate::cpu_topology::test_selection(1),
            },
            CpuAllocationRule {
                enabled: true,
                selector: r"C:\Apps\Backup\backup.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(0),
                visible_window_selection: crate::cpu_topology::test_selection(0),
                background_selection: crate::cpu_topology::test_selection(0),
            },
            CpuAllocationRule {
                enabled: true,
                selector: r" C:\Apps\Worker\Worker.EXE".into(),
                focus_selection: crate::cpu_topology::test_selection(0b001),
                visible_window_selection: crate::cpu_topology::test_selection(0b010),
                background_selection: crate::cpu_topology::test_selection(0b100),
            },
        ];

        assert!(matching_rule(&rules, Path::new(r"c:\apps\worker\worker.exe")).is_some());
        assert!(matching_rule(&rules, Path::new(r"C:\Apps\Browser\browser.exe")).is_none());
        assert!(matching_rule(&rules, Path::new(r"C:\Apps\Backup\backup.exe")).is_none());
        assert!(matching_rule(&rules, Path::new(r"D:\Other\worker.exe")).is_none());

        let literal_rules = [CpuAllocationRule {
            selector: r"C:\Apps\Worker\Worker.EXE ".into(),
            ..rules[2].clone()
        }];
        assert!(matching_rule(&literal_rules, Path::new(r"c:\apps\worker\worker.exe")).is_none());
        assert!(
            matching_rule(&literal_rules, Path::new(literal_rules[0].selector.value())).is_some()
        );
    }

    #[test]
    fn uncertain_path_neither_authorizes_a_name_rule_nor_yields_to_automatic_placement() {
        use crate::config::executable_identity::ComparisonFixture;

        let path = Path::new(r"C:\Apps\worker.exe");
        let name = CpuAllocationRule {
            enabled: true,
            selector: ExecutableSelector::from_name("worker.exe").unwrap(),
            focus_selection: crate::cpu_topology::test_selection(1),
            visible_window_selection: crate::cpu_topology::test_selection(1),
            background_selection: crate::cpu_topology::test_selection(1),
        };
        let blocked = CpuAllocationRule {
            enabled: false,
            selector: r"C:\Apps\WORKER.exe".into(),
            ..name.clone()
        };
        let rules = [name, blocked];
        let select = |matched| {
            resolve_rule(
                &rules,
                path,
                &ComparisonFixture {
                    name: Some(true),
                    path: matched,
                },
            )
        };
        assert!(select(None).is_err());
        assert!(matches!(select(Some(true)), Ok(None)));
        assert_eq!(select(Some(false)).unwrap(), Some(&rules[0]));
    }

    #[test]
    fn process_name_prefilter_allows_trimmed_and_unicode_rule_spellings() {
        let rule = |path: &str| CpuAllocationRule {
            enabled: true,
            selector: path.into(),
            focus_selection: crate::cpu_topology::test_selection(1),
            visible_window_selection: crate::cpu_topology::test_selection(1),
            background_selection: crate::cpu_topology::test_selection(1),
        };
        let rules = [
            rule(r" C:\Apps\Worker.EXE"),
            rule("C:\\Apps\\worker.exe\u{3000}"),
            rule(r"C:\Apps\éditeur.exe"),
            rule(r"C:\Apps\ leading.exe"),
        ];
        let names = enabled_rule_process_names(&rules);
        let unicode_names = names
            .iter()
            .map(String::as_str)
            .filter(|name| !name.is_ascii())
            .collect::<Vec<_>>();
        for name in [
            "worker.exe",
            "Éditeur.exe",
            " leading.exe",
            "worker.exe\u{3000}",
        ] {
            assert!(process_name_may_match(&names, &unicode_names, name));
        }
        assert!(!process_name_may_match(
            &names,
            &unicode_names,
            "different.exe"
        ));
        assert!(matching_rule(&rules, Path::new(r"D:\Other\éditeur.exe")).is_none());
    }

    #[test]
    fn cpu_allocation_rule_prefers_focus_then_visible_window_then_background() {
        let rule = CpuAllocationRule {
            enabled: true,
            selector: r"C:\Apps\Worker\worker.exe".into(),
            focus_selection: crate::cpu_topology::test_selection(0b001),
            visible_window_selection: crate::cpu_topology::test_selection(0b010),
            background_selection: crate::cpu_topology::test_selection(0b100),
        };

        assert_eq!(
            cpu_allocation_rule_selection(&rule, true, true)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b001
        );
        assert_eq!(
            cpu_allocation_rule_selection(&rule, false, true)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b010
        );
        assert_eq!(
            cpu_allocation_rule_selection(&rule, false, false)
                .resolve_group_zero(&crate::cpu_topology::test_topology())
                .unwrap(),
            0b100
        );
    }

    #[test]
    fn cpu_allocation_observations_are_required_only_when_tiers_differ() {
        for (focus, visible, background, expected) in [
            (1, 1, 1, (false, false)),
            (2, 1, 1, (true, false)),
            (1, 1, 2, (true, true)),
            (2, 1, 2, (true, true)),
        ] {
            let rule = CpuAllocationRule {
                enabled: true,
                selector: r"C:\Apps\Worker\worker.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(focus),
                visible_window_selection: crate::cpu_topology::test_selection(visible),
                background_selection: crate::cpu_topology::test_selection(background),
            };
            assert_eq!(cpu_allocation_observation_requirements(&[rule]), expected);
        }
    }

    #[test]
    fn changed_foreground_identity_pauses_both_allocation_modes() {
        let foreground_process = ProcessInfo {
            id: std::process::id(),
            creation_time: Some(0),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name: "test process".to_owned(),
            image_path: None,
        };
        for (owner, mode, feature) in [
            (
                ControlOwner::CpuSetsSoft,
                CpuAllocationMode::SoftCpuSets,
                ActionLogFeature::CpuSetsSoft,
            ),
            (
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationMode::HardAffinity,
                ActionLogFeature::ProcessorAffinityHard,
            ),
        ] {
            let mut observations =
                CycleObservations::with_processes(vec![foreground_process.clone()])
                    .with_foreground_source(|| Some(std::process::id()));
            let mut manager = CpuAllocationManager::with_action_log_feature(feature);
            let mut coordinator = CpuAllocationCoordinator::default();
            let mut action_log = ActionLog::default();
            let mut settings = CpuAllocationSettings {
                enabled: true,
                rules: vec![CpuAllocationRule {
                    enabled: true,
                    selector: r"C:\Apps\Worker\worker.exe".into(),
                    focus_selection: crate::cpu_topology::test_selection(1),
                    visible_window_selection: crate::cpu_topology::test_selection(2),
                    background_selection: crate::cpu_topology::test_selection(2),
                }],
            };
            let mut update = |settings: &CpuAllocationSettings| {
                manager.update(
                    &mut coordinator,
                    owner,
                    settings,
                    &[],
                    &ProcessGuardSettings::default(),
                    (mode, feature),
                    true,
                    true,
                    &mut observations,
                    &mut action_log,
                )
            };

            assert!(update(&settings).observation_paused);

            settings.rules[0].focus_selection = settings.rules[0].background_selection.clone();
            let independent = update(&settings);
            assert!(!independent.observation_paused);
            assert_eq!(independent.scanned_processes, 1);
        }
    }

    #[test]
    fn builtin_exclusions_cover_sensitive_windows_shell_processes() {
        for process_name in [
            "explorer.exe",
            "RtkAudUService64.exe",
            "SearchApp.exe",
            "SearchHost.exe",
            "SystemSettings.exe",
            "TextInputHost.exe",
        ] {
            assert!(is_builtin_process_excluded(process_name), "{process_name}");
        }

        assert!(!is_builtin_process_excluded("chat.exe"));
    }

    #[test]
    fn repeated_failures_suppress_future_cpu_allocation_attempts_once() {
        let mut manager = CpuAllocationManager::default();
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
        assert!(
            manager
                .check_process_suppression(43, "app.exe", r"C:/Apps/app.exe", &mut log)
                .suppressed
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].process_name, "app.exe");
        assert_eq!(entries[0].result, ActionLogResult::Skipped);
    }

    #[test]
    fn configured_action_log_feature_is_used_for_suppression_entries() {
        let mut manager =
            CpuAllocationManager::with_action_log_feature(ActionLogFeature::ProcessorAffinityHard);
        let mut log = ActionLog::new(8);

        manager.record_process_failure("app.exe");
        manager.record_process_failure("app.exe");
        manager.record_process_failure("app.exe");
        assert!(manager.is_process_suppressed(42, "app.exe", &mut log));

        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::ProcessorAffinityHard);
        assert!(entries[0].reason.contains("Processor Affinity (Hard)"));
    }

    #[test]
    fn restorations_are_logged_against_the_actual_managed_owner() {
        let mut log = ActionLog::new(8);

        record_cpu_allocation_restorations(
            vec![
                ControlOwner::CpuSetsSoft,
                ControlOwner::AdaptiveEngine,
                ControlOwner::CpuSetsSoft,
                ControlOwner::InstanceBalancing,
            ],
            "settings changed",
            &mut log,
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].feature, ActionLogFeature::CpuSetsSoft);
        assert!(entries[0].reason.contains("2 CPU allocation properties"));
        assert_eq!(entries[1].feature, ActionLogFeature::InstanceBalancing);
        assert!(entries[1].reason.contains("1 CPU allocation property"));
        assert_eq!(entries[2].feature, ActionLogFeature::AdaptiveEngine);
    }

    #[test]
    fn cross_owner_release_failure_is_not_charged_to_the_releasing_status() {
        let mut manager =
            CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
        let mut failures = CpuAllocationFailures::default();
        let mut log = ActionLog::new(8);

        manager.merge_release_summary(
            CpuAllocationReleaseSummary {
                restored_owners: Vec::new(),
                failures: vec![
                    crate::control::cpu_allocation::CpuAllocationReleaseFailure {
                        owner: ControlOwner::CpuSetsSoft,
                        process_id: 42,
                        process_name: "worker.exe".to_owned(),
                        property: "CPU Sets (Soft)",
                        error: ProcessControlError::Failed(
                            "injected restoration failure".to_owned(),
                        ),
                    },
                ],
            },
            ControlOwner::AdaptiveEngine,
            &mut log,
            "settings changed",
            &mut failures,
        );

        assert_eq!(failures.count, 0);
        assert!(failures.last_error.is_none());
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::CpuSetsSoft);
        assert_eq!(entries[0].result, ActionLogResult::Failed);
    }

    #[test]
    fn pending_handoff_application_uses_the_effective_owner_log() {
        let mut log = ActionLog::new(8);

        record_cpu_allocation_reconciliation(
            CpuAllocationReconciliationSummary {
                applications: vec![
                    crate::control::cpu_allocation::CpuAllocationReconciledApplication {
                        owner: ControlOwner::AdaptiveEngine,
                        process_id: 42,
                        process_name: "worker.exe".to_owned(),
                        request: CpuAllocationRequest::HardAffinity {
                            selection: crate::cpu_topology::test_selection(0b0011),
                        },
                    },
                    crate::control::cpu_allocation::CpuAllocationReconciledApplication {
                        owner: ControlOwner::InstanceBalancing,
                        process_id: 43,
                        process_name: "balanced.exe".to_owned(),
                        request: CpuAllocationRequest::SoftCpuSets {
                            selection: crate::cpu_topology::test_selection(0b0011),
                        },
                    },
                ],
                ..Default::default()
            },
            &mut log,
        );

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].feature, ActionLogFeature::AdaptiveEngine);
        assert_eq!(entries[0].result, ActionLogResult::Applied);
        assert!(entries[0].reason.contains("Processor Affinity (Hard)"));
        assert_eq!(entries[1].feature, ActionLogFeature::InstanceBalancing);
        assert!(entries[1].reason.contains("Instance Balancing"));
    }

    #[test]
    fn first_cpu_allocation_suppression_reports_auto_exclusion_once() {
        let mut manager =
            CpuAllocationManager::with_action_log_feature(ActionLogFeature::CpuSetsSoft);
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
    fn built_in_exclusions_include_system_processes() {
        assert!(is_builtin_process_excluded("csrss.exe"));
        assert!(is_builtin_process_excluded("winlogon.exe"));
        assert!(!is_builtin_process_excluded("browser.exe"));
    }

    #[test]
    fn hybrid_topology_classifies_min_and_max_efficiency_classes() {
        assert_eq!(processor_kind(0, 0, 1), LogicalProcessorKind::Efficiency);
        assert_eq!(processor_kind(1, 0, 1), LogicalProcessorKind::Performance);
        assert_eq!(processor_kind(2, 0, 3), LogicalProcessorKind::Standard);
    }
}

#[cfg(test)]
mod topology_tests;
