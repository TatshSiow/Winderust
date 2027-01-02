//! Execute one Adaptive Engine pass with the existing shared observations and controllers.
use super::placement_generation::{self, CpuAllocationManager};
use std::{
    borrow::Cow,
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    audio_activity::active_audio_process_ids,
    config::{
        AdaptiveEngineProcessSettings, AdaptiveGameProfile, AdaptiveRestraintPriority,
        CpuAllocationRule, PowerSourceProfile, ProcessGuardSettings,
    },
    control::{
        cpu_allocation::{CpuAllocationCoordinator, CpuAllocationReconciliationSummary},
        priority_efficiency::{
            AdaptiveRestraintPreflight, PriorityClassClaim, PriorityClassPreservation,
            PriorityClassValue, PriorityEfficiencyController, PriorityEfficiencyReleaseSummary,
            ProcessPropertyApplyOutcome,
        },
        process::{ControlOwner, ProcessControlError, ProcessControlTarget, ProcessIdentity},
    },
    cpu::{PerProcessorUsageMonitor, ProcessCpuSample},
    cpu_topology::{CpuSelection, LogicalProcessorInfo, LogicalProcessorKind},
    features::cpu_control::{
        adaptive_engine_process::*,
        cpu_allocation::{self, CpuAllocationMode, CpuAllocationTarget},
    },
    features::{priority_control::skip_priority_target, record_process_mutation_failure},
    foreground::{
        process_count_label,
        process_list::{
            observed_process_executable_path_and_cpu, process_age, verified_process_executable_path,
        },
        process_session_id, same_executable_path, ProcessInfo,
    },
    process_values::{AdaptiveRestraintState, ProcessTargetKey},
    rules::{
        execution_failure::process_failure_key, execution_failure_suppression_threshold,
        ExecutionFailureTracker, RunningAppSelection,
    },
    runtime::observations::{
        foreground_process_group_ids, AdaptiveWorkload, CycleObservations, ExecutableObservations,
        ForegroundCpuHistory, ObservationSources,
    },
};

mod eligibility;
mod observations;
mod process_control;
mod restraint;
mod sampling;

use eligibility::ProcessEligibility;
use observations::{PressureObservation, ProcessExclusions};
use process_control::*;
use restraint::{RestraintOutcome, RestraintPass};
use sampling::{CandidateRules, CandidateSamples};

#[cfg(feature = "runtime-benchmark")]
use crate::runtime::pressure_trace::{self, PressureEvent};

/// Runtime retains exact identity for reconciliation. Presentation only needs a label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdaptiveRestraintProcess {
    pub(super) process: ProcessIdentity,
    pub(crate) state: AdaptiveRestraintState,
}

impl AdaptiveRestraintProcess {
    pub(crate) fn display_identity(&self) -> (&str, u32) {
        (&self.process.name, self.process.id)
    }

    #[cfg(test)]
    pub(crate) fn for_test(id: u32, name: &str, state: AdaptiveRestraintState) -> Self {
        Self {
            process: ProcessIdentity::new(
                id,
                name.into(),
                format!(r"C:\Apps\{name}").into(),
                1,
                None,
            ),
            state,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdaptiveEngineProcessSnapshot {
    pub(crate) source: Option<PowerSourceProfile>,
    pub(crate) waiting_for_power_source: bool,
    pub zones: DynamicResourceZoneSnapshot,
    pub enabled: bool,
    pub observation_paused: bool,
    pub scanned_processes: usize,
    pub adjusted_processes: usize,
    pub cpu_pressure_restraint_active: bool,
    pub(crate) game_match: Option<(u32, u8, u8)>,
    pub(crate) game_identity_unknown: bool,
    pub(crate) restraint_yielded_to_priority: bool,
    pub(crate) restraint_yielded_to_efficiency: bool,
    pub(crate) restraint_idle_pause: Option<RestraintIdlePause>,
    pub(crate) restraint_processes: Option<Arc<[AdaptiveRestraintProcess]>>,
    pub foreground_cpu_usage_tenths: Option<u16>,
    pub skipped_processes: usize,
    pub failed_processes: usize,
    pub auto_excluded_processes: Vec<String>,
    pub last_error: Option<String>,
}

pub struct AdaptiveEngineProcessManager {
    foreground_cpu_history: ForegroundCpuHistory,
    tracked_processes: BTreeMap<u32, TrackedProcess>,
    background_pressure_active: bool,
    source_release: Option<PriorityFailures>,
    cpu_allocation: CpuAllocationManager,
    placement: PlacementHistory,
    allocation_settings: Option<AdaptiveEngineProcessSettings>,
    allocation_foreground: Option<AdaptiveWorkload>,
    previous_game: Option<GameWorkload>,
    per_processor_usage: PerProcessorUsageMonitor,
    failure_suppression: ExecutionFailureTracker,
    #[cfg(test)]
    pub(crate) candidate_reads: Option<Vec<u32>>,
}

impl Default for AdaptiveEngineProcessManager {
    fn default() -> Self {
        Self {
            foreground_cpu_history: ForegroundCpuHistory::default(),
            tracked_processes: BTreeMap::new(),
            background_pressure_active: false,
            source_release: None,
            cpu_allocation: CpuAllocationManager::with_action_log_feature(
                ActionLogFeature::AdaptiveEngine,
            ),
            placement: PlacementHistory::default(),
            allocation_settings: None,
            allocation_foreground: None,
            previous_game: None,
            per_processor_usage: PerProcessorUsageMonitor::default(),
            failure_suppression: ExecutionFailureTracker::default(),
            #[cfg(test)]
            candidate_reads: None,
        }
    }
}

pub struct AdaptiveEngineProcessUpdate<'a> {
    pub settings: &'a AdaptiveEngineProcessSettings,
    pub game_profiles: &'a [AdaptiveGameProfile],
    pub process_guard: &'a ProcessGuardSettings,
    pub automation_enabled: bool,
    pub allow_cross_session_process_control: bool,
    pub foreground_process_id: Option<u32>,
    pub total_cpu_usage_percent: Option<f32>,
    pub user_idle_for: Option<Duration>,
    // Disabled and an enabled search with no matches have different refresh needs.
    pub running_app: Option<&'a RunningAppSelection>,
    pub explicit_cpu_allocation_rules: &'a [&'a [CpuAllocationRule]],
    pub observations: &'a mut CycleObservations,
}

impl AdaptiveEngineProcessManager {
    pub(crate) fn invalidate_allocation_selection(&mut self) {
        self.placement = PlacementHistory::default();
        self.cpu_allocation.invalidate_zone_generation();
    }

    pub(crate) fn reset_pressure_observations(&mut self, _reason: &str) {
        #[cfg(feature = "runtime-benchmark")]
        if self.background_pressure_active {
            pressure_trace::record(|| PressureEvent::Reset {
                reason: _reason.to_owned(),
            });
        }
        self.foreground_cpu_history = ForegroundCpuHistory::default();
        self.previous_game = None;
        self.tracked_processes.clear();
        self.background_pressure_active = false;
        self.per_processor_usage = PerProcessorUsageMonitor::default();
    }

    pub(crate) fn pause_for_unknown_power_source(
        &mut self,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> AdaptiveEngineProcessSnapshot {
        let owner = ControlOwner::AdaptiveEngine;
        let mut failed = self.source_release.take().unwrap_or_else(|| {
            self.invalidate_allocation_selection();
            self.clear_all(
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                "power source is unknown",
            )
        });
        // The controllers retain and retry failed restores at their own cadence.
        if failed.count > 0
            && cpu_allocation_coordinator.policy_managed_process_count(owner) == 0
            && priority_efficiency_controller.policy_managed_process_count(owner) == 0
        {
            failed = PriorityFailures::default();
        }
        let status = AdaptiveEngineProcessSnapshot {
            waiting_for_power_source: true,
            enabled: true,
            observation_paused: true,
            failed_processes: failed.count,
            last_error: failed.last_error.clone(),
            ..Default::default()
        };
        self.source_release = Some(failed);
        status
    }

    /// None defers this pass until By Running App checks the current catalog.
    pub fn update(
        &mut self,
        input: AdaptiveEngineProcessUpdate<'_>,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> Option<AdaptiveEngineProcessSnapshot> {
        #[cfg(test)]
        if let Some(mut reads) = self.candidate_reads.take() {
            // Log eligibility without supplying CPU evidence that could qualify a synthetic target.
            let status = self.update_with_activity(
                input,
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                |id| {
                    reads.push(id);
                    None
                },
                || Ok(BTreeSet::new()),
            );
            self.candidate_reads = Some(reads);
            return status;
        }
        self.update_with_activity(
            input,
            cpu_allocation_coordinator,
            priority_efficiency_controller,
            action_log,
            process_cpu_sample,
            active_audio_process_ids,
        )
    }

    fn update_with_activity(
        &mut self,
        input: AdaptiveEngineProcessUpdate<'_>,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        sample_process_cpu: impl FnMut(u32) -> Option<(ProcessCpuSample, u64)>,
        read_active_audio: impl FnOnce() -> Result<BTreeSet<u32>, String>,
    ) -> Option<AdaptiveEngineProcessSnapshot> {
        self.source_release = None;
        let AdaptiveEngineProcessUpdate {
            settings,
            game_profiles,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            foreground_process_id,
            total_cpu_usage_percent,
            user_idle_for,
            running_app,
            explicit_cpu_allocation_rules,
            observations,
        } = input;

        cpu_allocation_coordinator.set_restore_child_affinity(
            automation_enabled
                && settings.restore_child_affinity
                && settings.cpu_allocation_method.is_hard_affinity(),
        );
        if !automation_enabled || !settings.has_enabled_policies() {
            let reason = if automation_enabled {
                "Adaptive Engine disabled"
            } else {
                "automation disabled"
            };
            let failed = self.clear_all(
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                reason,
            );
            self.failure_suppression.clear();
            return Some(AdaptiveEngineProcessSnapshot {
                zones: DynamicResourceZoneSnapshot {
                    status: if failed.count > 0 {
                        ZoneStatus::Degraded
                    } else {
                        ZoneStatus::Disabled
                    },
                    reason: if failed.count > 0 { "zone_retry" } else { "" },
                    ..Default::default()
                },
                enabled: false,
                failed_processes: failed.count,
                last_error: failed.last_error,
                ..Default::default()
            });
        }

        let limit_during_restraint = settings.background_processor_limit_scoped();
        let background_limit_enabled = settings.background_processor_limit_enabled();
        let independent_limit_enabled = background_limit_enabled && !limit_during_restraint;
        let restraint_idle_pause = RestraintIdlePause::detect(settings, user_idle_for);
        if let Some(pause) = restraint_idle_pause
            .filter(|_| !independent_limit_enabled && !settings.dynamic_resource_zones_enabled)
        {
            let failed = self.clear_all(
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                pause.release_reason(),
            );
            return Some(AdaptiveEngineProcessSnapshot {
                enabled: true,
                restraint_idle_pause,
                failed_processes: failed.count,
                last_error: failed.last_error,
                ..Default::default()
            });
        }

        let uses_running_app = running_app.is_some();
        let running_app = running_app.unwrap_or(&RunningAppSelection::NoMatch);
        if running_app.is_unknown() {
            return Some(self.pause_for_observation_failure(
                settings.dynamic_resource_zones_enabled,
                restraint_idle_pause,
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                ("By Running App selection is unknown", None),
            ));
        }
        let Some(foreground_id) = foreground_process_id else {
            return Some(self.pause_for_unknown_focus(
                settings.dynamic_resource_zones_enabled,
                restraint_idle_pause,
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
            ));
        };

        let current_process_id = std::process::id();
        let Some(current_session_id) = observations.current_session_id() else {
            let failed = self.clear_all(
                cpu_allocation_coordinator,
                priority_efficiency_controller,
                action_log,
                "current Windows session is unknown",
            );
            return Some(AdaptiveEngineProcessSnapshot {
                zones: DynamicResourceZoneSnapshot {
                    status: if settings.dynamic_resource_zones_enabled {
                        ZoneStatus::Unavailable
                    } else {
                        ZoneStatus::Disabled
                    },
                    reason: "zone_observations",
                    ..Default::default()
                },
                enabled: true,
                failed_processes: failed.count,
                observation_paused: true,
                restraint_idle_pause,
                last_error: failed.last_error,
                ..Default::default()
            });
        };

        let exclusions = ProcessExclusions::new(settings);
        let PressureObservation {
            foreground_processes,
            foreground_group,
            foreground_cpu_usage_percent,
            foreground_workload,
            background_catalog,
            visible_window_process_group_ids,
            mut executable_paths,
        } = match self.observe_pressure(
            &exclusions,
            foreground_id,
            total_cpu_usage_percent,
            cpu_allocation_coordinator,
            observations,
        ) {
            Ok(pressure) => pressure,
            Err(failure) => {
                return Some(self.pause_for_observation_failure(
                    settings.dynamic_resource_zones_enabled,
                    restraint_idle_pause,
                    cpu_allocation_coordinator,
                    priority_efficiency_controller,
                    action_log,
                    failure,
                ));
            }
        };
        let foreground_cpu_usage_tenths = foreground_cpu_usage_percent.map(percent_tenths);
        let background_pressure_triggered = background_catalog.is_some();
        let processes = background_catalog.as_deref().unwrap_or_default();
        // Background thresholds cannot start pressure. Resolve them only on a pass
        // that already needed the catalog, after validating foreground ancestry.
        let game = if background_pressure_triggered && !game_profiles.is_empty() {
            let resolved = game_workload(
                settings,
                game_profiles,
                || {
                    processes.iter().find(|p| {
                        p.id == foreground_id
                            && p.creation_time.is_some()
                            && p.creation_time == foreground_workload.get(&foreground_id).copied()
                    })
                },
                current_session_id,
                &crate::platform::windows::executable_identity::verified_executable_paths(),
                |process| observations.observed_process_executable_path(process),
            );
            let Ok(game) = resolved else {
                let mut paused = self.pause_for_observation_failure(
                    settings.dynamic_resource_zones_enabled,
                    restraint_idle_pause,
                    cpu_allocation_coordinator,
                    priority_efficiency_controller,
                    action_log,
                    ("Game profile identity is unknown", None),
                );
                paused.game_identity_unknown = true;
                return Some(paused);
            };
            game
        } else {
            None
        };
        let refresh_for_game = uses_running_app && game.is_some() && self.previous_game != game;
        let foreground_changed = self.allocation_foreground.as_ref() != Some(&foreground_workload);
        let thresholds = game.map_or_else(|| settings.into(), |matched| matched.thresholds);
        if refresh_allocation_settings(
            &mut self.allocation_settings,
            &mut self.tracked_processes,
            settings,
            foreground_changed,
            self.previous_game,
            game,
        ) {
            self.invalidate_allocation_selection();
            self.allocation_foreground = Some(foreground_workload);
        }
        self.previous_game = game;
        // A newly eligible process can be missing from a cached NoMatch or precede
        // the old winner. The worker refreshes from this catalog before the next
        // Adaptive pass. Remember the transition so that pass can proceed.
        if refresh_for_game {
            return None;
        }
        let scanned_processes = processes.len();
        let mut failures = PriorityFailures::default();
        let focus_and_launch_profile_target = (background_limit_enabled
            || settings.dynamic_resource_zones_enabled)
            && foreground_processes
                .iter()
                .find(|process| process.id == foreground_id)
                .is_some_and(|process| {
                    !running_app.excludes(
                        process.id,
                        process.creation_time,
                        process.image_path.as_deref(),
                    ) && !exclusions.excludes_name(process)
                        && focus_process_priority_eligible(
                            process_guard,
                            foreground_id,
                            &process.name,
                            current_process_id,
                            current_session_id,
                        )
                        && process.creation_time.is_some_and(|created| {
                            focus_and_launch_profile_eligible(foreground_id, created)
                        })
                        && (!exclusions.exact_paths_required
                            || !cached_executable_path(process, &mut executable_paths).is_some_and(
                                |path| {
                                    settings.excludes_executable_path(path, &ExecutableObservations)
                                },
                            ))
                });
        let AdaptiveActions {
            restraint: cpu_pressure_restraint_applies,
            placement: policies,
            independent_placement: independent_placement_applies,
        } = adaptive_actions(
            settings,
            restraint_idle_pause,
            background_pressure_triggered,
            focus_and_launch_profile_target,
            foreground_cpu_usage_percent,
            total_cpu_usage_percent,
            foreground_changed,
        );
        let placement_applies = policies.limit || policies.zones;
        let zone_grace = focus_and_launch_profile_target;
        let restore_child_affinity =
            cpu_allocation_coordinator.has_adaptive_child_affinity_candidates();
        let service_process_ids = if settings.exclude_service_hosts
            && (cpu_pressure_restraint_applies || placement_applies || restore_child_affinity)
        {
            match observations.service_process_ids() {
                Ok(ids) => Some(ids),
                Err(error) => {
                    return Some(self.pause_for_observation_failure(
                        settings.dynamic_resource_zones_enabled,
                        restraint_idle_pause,
                        cpu_allocation_coordinator,
                        priority_efficiency_controller,
                        action_log,
                        ("Windows service hosts unavailable", Some(error)),
                    ));
                }
            }
        } else {
            None
        };
        let eligibility = ProcessEligibility {
            process_guard,
            current_process_id,
            current_session_id,
            running_app,
            allow_cross_session_process_control,
            explicit_cpu_allocation_rules,
            exclusions: &exclusions,
            service_process_ids: service_process_ids.as_deref(),
        };
        let child_catalog = if restore_child_affinity {
            exclusions.processes(observations).ok()
        } else {
            None
        };
        // Adaptive can be the first reader of the full catalog. Defer before any
        // child restoration or candidate sampling, without releasing healthy claims.
        if running_app
            .winner()
            .and_then(|id| observations.process_generation_lost(id))
            == Some(true)
        {
            return None;
        }
        if let Some(catalog) = child_catalog {
            eligibility.restore_child_affinity(
                &catalog,
                cpu_allocation_coordinator,
                action_log,
                &mut failures,
            );
        }
        let mut restrainable_processes = eligibility.restraint_catalog(
            processes,
            foreground_id,
            &foreground_group,
            &visible_window_process_group_ids,
            cpu_pressure_restraint_applies,
        );
        let mut zones = DynamicResourceZoneSnapshot {
            status: if settings.dynamic_resource_zones_enabled {
                ZoneStatus::Waiting
            } else {
                ZoneStatus::Disabled
            },
            reason: if zone_grace {
                "zone_grace"
            } else {
                "zone_waiting"
            },
            ..Default::default()
        };
        let mut zone_background_targets = Vec::new();
        let mut zone_foreground_targets = Vec::new();

        let mut cpu_allocation_targets = Vec::new();
        let mut restraint_allocation_selection = None;
        let mut restraint_candidates = Vec::new();
        let topology_observation = (placement_applies
            || cpu_allocation_coordinator.needs_topology_observation())
        .then(|| observations.cpu_topology());
        let topology = topology_observation
            .as_ref()
            .map(|value| value.as_deref().map_err(String::as_str));
        let mut allocation_error = None;
        let audio_process_ids = cpu_pressure_restraint_applies
            .then(|| {
                read_active_audio().map_err(|error| {
                    failures.last_error = Some(format!(
                        "CPU Pressure Restraint is waiting for audio activity: {error}"
                    ));
                })
            })
            .and_then(Result::ok);
        if audio_process_ids.is_some() || independent_placement_applies {
            let inputs = policies.prepare(settings, topology, Instant::now());
            let usages = if inputs.should_sample_load() {
                self.per_processor_usage.sample()
            } else {
                self.per_processor_usage = PerProcessorUsageMonitor::default();
                None
            };
            let PlacementSelections {
                limit: cpu_allocation_selection,
                zones: zone_selections,
                error,
            } = self.placement.select(inputs, usages.as_deref(), &mut zones);
            allocation_error = error;
            let independent_limit = cpu_allocation_selection
                .as_ref()
                .filter(|_| !limit_during_restraint);
            let CandidateSamples {
                placement: adaptive_engine_process_candidates,
                restraint,
            } = self.sample_candidates(
                CandidateRules {
                    settings,
                    thresholds,
                    process_guard,
                    explicit_cpu_allocation_rules,
                    exact_paths_required: exclusions.exact_paths_required,
                    independent_placement_applies,
                    audio_process_ids: audio_process_ids.as_ref(),
                },
                &mut restrainable_processes,
                &mut executable_paths,
                priority_efficiency_controller,
                cpu_allocation_coordinator,
                sample_process_cpu,
            );
            restraint_candidates = restraint;
            let placement = plan_background_placement(
                settings,
                thresholds,
                adaptive_engine_process_candidates,
                &restrainable_processes,
                &mut self.tracked_processes,
                independent_limit,
                zone_selections.as_ref().map(|(_, background)| background),
            );
            cpu_allocation_targets = placement.limits;
            zone_background_targets = placement.zones;
            if let Some((foreground_selection, background_selection)) = zone_selections
                .as_ref()
                .filter(|_| !zone_background_targets.is_empty())
            {
                zones.foreground_processors = foreground_selection.processors().len() as u32;
                zones.background_processors = background_selection.processors().len() as u32;
                zone_foreground_targets = eligibility.foreground_zone_targets(
                    processes,
                    foreground_id,
                    &foreground_group,
                    &mut executable_paths,
                    foreground_selection,
                );
            }
            if limit_during_restraint {
                restraint_allocation_selection = cpu_allocation_selection;
            }
        } else {
            self.tracked_processes.clear();
            self.placement = PlacementHistory::default();
            self.per_processor_usage = PerProcessorUsageMonitor::default();
        }

        let RestraintOutcome {
            cpu_allocation_targets,
            placement_limit,
            placement_attempts,
            skipped_processes,
            yielded_to_priority,
            yielded_to_efficiency,
            mut auto_excluded_processes,
        } = self.reconcile_restraint(
            RestraintPass {
                settings,
                explicit_cpu_allocation_rules,
                allow_cross_session_process_control,
                restraint_idle_pause,
                priority_efficiency_controller,
                cpu_allocation_coordinator,
                action_log,
                failures: &mut failures,
            },
            restraint_candidates,
            restraint_allocation_selection,
            cpu_allocation_targets,
        );

        let attempted_zones = zones.prepare(
            policies.zones,
            &zone_background_targets,
            &zone_foreground_targets,
        );
        let allocation = if let Some(topology) = topology {
            self.cpu_allocation.reconcile_targets(
                cpu_allocation_coordinator,
                topology,
                ControlOwner::AdaptiveEngine,
                process_guard,
                cpu_allocation_targets,
                placement_limit,
                attempted_zones.then_some((zone_background_targets, zone_foreground_targets)),
                scanned_processes,
                allow_cross_session_process_control,
                action_log,
            )
        } else {
            self.cpu_allocation.reconcile_empty_generation(
                cpu_allocation_coordinator,
                ControlOwner::AdaptiveEngine,
                scanned_processes,
                action_log,
            )
        };
        self.confirm_placement_attempts(placement_attempts, cpu_allocation_coordinator);
        zones.record_allocation(
            &allocation,
            attempted_zones,
            settings.dynamic_resource_zones_enabled,
        );
        let mut cpu_allocation_snapshot = allocation.snapshot;
        if let Some(error) = allocation_error {
            cpu_allocation_snapshot.last_error.get_or_insert(error);
        }
        auto_excluded_processes.extend(cpu_allocation_snapshot.auto_excluded_processes);
        failures.count += cpu_allocation_snapshot.failed_processes;
        if failures.last_error.is_none() {
            failures.last_error = cpu_allocation_snapshot.last_error;
        }
        Some(AdaptiveEngineProcessSnapshot {
            source: None,
            waiting_for_power_source: false,
            zones,
            enabled: true,
            observation_paused: false,
            scanned_processes,
            adjusted_processes: 0,
            cpu_pressure_restraint_active: cpu_pressure_restraint_applies,
            game_match: game.map(GameWorkload::status),
            game_identity_unknown: false,
            restraint_yielded_to_priority: game.is_some() && yielded_to_priority,
            restraint_yielded_to_efficiency: game.is_some() && yielded_to_efficiency,
            restraint_idle_pause,
            restraint_processes: None,
            foreground_cpu_usage_tenths,
            skipped_processes,
            failed_processes: failures.count,
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
            last_error: failures.last_error,
        })
    }

    fn pause_for_unknown_focus(
        &mut self,
        zones_enabled: bool,
        restraint_idle_pause: Option<RestraintIdlePause>,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
    ) -> AdaptiveEngineProcessSnapshot {
        self.pause_for_observation_failure(
            zones_enabled,
            restraint_idle_pause,
            cpu_allocation_coordinator,
            priority_efficiency_controller,
            action_log,
            ("foreground app is unknown", None),
        )
    }

    fn pause_for_observation_failure(
        &mut self,
        zones_enabled: bool,
        restraint_idle_pause: Option<RestraintIdlePause>,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        (reason, error): (&str, Option<String>),
    ) -> AdaptiveEngineProcessSnapshot {
        let failed = self.clear_all(
            cpu_allocation_coordinator,
            priority_efficiency_controller,
            action_log,
            reason,
        );
        let (status, reason) = if !zones_enabled {
            (ZoneStatus::Disabled, "")
        } else if failed.count > 0 {
            (ZoneStatus::Degraded, "zone_retry")
        } else {
            (ZoneStatus::Unavailable, "zone_observations")
        };
        AdaptiveEngineProcessSnapshot {
            zones: DynamicResourceZoneSnapshot {
                status,
                reason,
                ..Default::default()
            },
            enabled: true,
            failed_processes: failed.count,
            observation_paused: true,
            restraint_idle_pause,
            last_error: failed.last_error.or(error),
            ..Default::default()
        }
    }

    fn clear_all(
        &mut self,
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        priority_efficiency_controller: &mut PriorityEfficiencyController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> PriorityFailures {
        let mut failures = PriorityFailures::default();
        self.merge_controller_release(
            priority_efficiency_controller
                .release_all_priority_policy(ControlOwner::AdaptiveEngine),
            action_log,
            reason,
            "process priority",
            &mut failures,
        );
        self.reset_pressure_observations(reason);
        let cpu_allocation_snapshot = self.cpu_allocation.release_snapshot(
            cpu_allocation_coordinator,
            ControlOwner::AdaptiveEngine,
            reason,
            action_log,
        );
        failures.count += cpu_allocation_snapshot.failed_processes;
        if failures.last_error.is_none() {
            failures.last_error = cpu_allocation_snapshot.last_error;
        }
        failures
    }

    fn merge_controller_release(
        &mut self,
        summary: PriorityEfficiencyReleaseSummary,
        action_log: &mut ActionLog,
        reason: &str,
        property: &str,
        failures: &mut PriorityFailures,
    ) {
        if summary.restored_processes > 0 {
            action_log.record(
                ActionLogFeature::AdaptiveEngine,
                None,
                "",
                ActionLogResult::Restored,
                format!(
                    "Restored {property} for {}: {reason}.",
                    process_count_label(summary.restored_processes)
                ),
            );
        }
        for failure in summary.failures {
            record_process_mutation_failure(
                &mut self.failure_suppression,
                &failure.executable_path,
                &failure.error,
            );
            failures.record_control_error(
                &format!("Restore {}", failure.property),
                failure.process_id,
                &failure.process_name,
                failure.error,
                action_log,
            );
        }
    }

    fn is_executable_path_suppressed(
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
                ActionLogFeature::AdaptiveEngine,
                Some(process_id),
                process_name.trim().to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying Adaptive Engine after {} failed attempts.",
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
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        self.is_executable_path_suppressed(
            process_id,
            process_name,
            process_name,
            action_log,
            auto_excluded_processes,
        )
    }

    #[cfg(test)]
    fn record_process_failure(&mut self, process_name: &str) {
        self.failure_suppression
            .record_process_failure(process_name);
    }

    fn record_restraint_failure(
        &mut self,
        target: &ProcessControlTarget,
        error: ProcessControlError,
        action_log: &mut ActionLog,
        failures: &mut PriorityFailures,
    ) -> bool {
        let executable_path = target.executable_path.to_string_lossy();
        match error {
            ProcessControlError::ProcessExited => true,
            ProcessControlError::AccessDenied(error) => {
                self.failure_suppression
                    .suppress_process_failure(&executable_path);
                action_log.record(
                    ActionLogFeature::AdaptiveEngine,
                    Some(target.id),
                    &target.name,
                    ActionLogResult::Skipped,
                    error,
                );
                true
            }
            error => {
                record_process_mutation_failure(
                    &mut self.failure_suppression,
                    &executable_path,
                    &error,
                );
                failures.record_control_error(
                    "Apply CPU Pressure Restraint",
                    target.id,
                    &target.name,
                    error,
                    action_log,
                );
                false
            }
        }
    }

    fn clear_process_failure(&mut self, process_name: &str) {
        self.failure_suppression.clear_process_failure(process_name);
    }

    fn update_background_pressure(
        &mut self,
        settings: &AdaptiveEngineProcessSettings,
        foreground_cpu_usage_percent: Option<f32>,
        total_cpu_usage_percent: Option<f32>,
    ) -> bool {
        let decision = pressure_decision(
            settings,
            foreground_cpu_usage_percent,
            total_cpu_usage_percent,
            self.background_pressure_active,
            self.allocation_settings.as_ref(),
        );
        let active = decision.active;
        #[cfg(feature = "runtime-benchmark")]
        pressure_trace::record(|| {
            let was_active = self.background_pressure_active;
            let (system_threshold, foreground_threshold) = settings.pressure_thresholds();
            PressureEvent::Gate {
                source: settings.pressure_source,
                system_cpu_percent: total_cpu_usage_percent,
                foreground_cpu_percent: foreground_cpu_usage_percent,
                system_threshold,
                foreground_threshold,
                recovery_band: RECOVERY_BAND_PERCENT,
                was_active,
                active,
                decision: decision.reason,
            }
        });
        self.background_pressure_active = active;
        self.background_pressure_active
    }

    fn update_adaptive_engine_process_sample(
        &mut self,
        process_id: u32,
        executable_path: &str,
        settings: &AdaptiveEngineProcessSettings,
        thresholds: BackgroundThresholds,
        tier: AdaptiveEngineProcessTier,
        sample: Option<(ProcessCpuSample, u64)>,
    ) -> Option<AdaptiveEngineProcessDecision> {
        let Some((current, creation_time)) = sample else {
            self.tracked_processes.remove(&process_id);
            return None;
        };
        if self
            .tracked_processes
            .get(&process_id)
            .is_some_and(|process| {
                process.creation_time != creation_time
                    || process.tier != tier
                    || !same_executable_path(
                        Path::new(&process.executable_path),
                        Path::new(executable_path),
                    )
            })
        {
            self.tracked_processes.remove(&process_id);
        }
        let state = self
            .tracked_processes
            .entry(process_id)
            .or_insert_with(|| TrackedProcess {
                executable_path: executable_path.to_owned(),
                creation_time,
                tier,
                previous_cpu_time: None,
                last_usage_tenths: None,
                pressure_restraint: PressureRestraintEpisode::default(),
                below_since: None,
                active_since: None,
                selected: false,
            });
        executable_path.clone_into(&mut state.executable_path);

        state.sample(settings, thresholds, current)
    }
}

fn visible_window_group_ids(
    observations: &CycleObservations,
    processes: &[ProcessInfo],
    foreground_group: &BTreeSet<u32>,
    window_ids: &Arc<BTreeSet<u32>>,
    executable_paths: &mut BTreeMap<u32, String>,
) -> BTreeSet<u32> {
    let visible = observations.protected_processes(processes, Arc::clone(window_ids));
    processes
        .iter()
        .filter(|process| !foreground_group.contains(&process.id))
        .filter(|process| {
            window_ids.contains(&process.id)
                || (visible.may_contain(process)
                    && cached_executable_path(process, executable_paths)
                        .is_some_and(|path| visible.contains(process.id, Path::new(path))))
        })
        .map(|process| process.id)
        .collect()
}

fn cached_executable_path<'a>(
    process: &'a ProcessInfo,
    executable_paths: &'a mut BTreeMap<u32, String>,
) -> Option<&'a str> {
    cached_executable_path_with(process.id, executable_paths, || {
        verified_process_executable_path(process)
    })
}

fn cached_executable_path_with<'a>(
    process_id: u32,
    executable_paths: &'a mut BTreeMap<u32, String>,
    read: impl FnOnce() -> Option<Cow<'a, Path>>,
) -> Option<&'a str> {
    match executable_paths.entry(process_id) {
        Entry::Occupied(path) => Some(path.into_mut().as_str()),
        Entry::Vacant(entry) => match read()? {
            Cow::Borrowed(path) => path.to_str(),
            Cow::Owned(path) => {
                let path = path.into_os_string().into_string().ok()?;
                Some(entry.insert(path).as_str())
            }
        },
    }
}

fn verified_restraint_allocation_targets<'a>(
    restraint_processes: impl Iterator<Item = (&'a ProcessIdentity, AdaptiveRestraintState)>,
    successful_priority_targets: &BTreeSet<ProcessTargetKey>,
    explicit_cpu_allocation_rules: &[&[CpuAllocationRule]],
    mode: CpuAllocationMode,
    selection: &CpuSelection,
) -> Vec<CpuAllocationTarget> {
    restraint_processes
        .filter_map(|(process, state)| {
            if state != AdaptiveRestraintState::Verified
                || !successful_priority_targets.contains(&process.key())
            {
                return None;
            }
            let path = process.executable_path.to_str()?;
            if cpu_allocation::contains_process(explicit_cpu_allocation_rules, path) {
                return None;
            }
            Some(CpuAllocationTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: path.to_owned(),
                mode,
                selection: selection.clone(),
                creation_time: process.creation_time,
            })
        })
        .collect()
}

pub(crate) fn focus_process_priority_eligible(
    process_guard: &ProcessGuardSettings,
    process_id: u32,
    process_name: &str,
    current_process_id: u32,
    current_session_id: u32,
) -> bool {
    let process_name = process_name.trim();
    !process_name.is_empty()
        && !skip_priority_target(process_id, current_process_id)
        && !process_guard.excludes(process_name)
        && process_session_id(process_id) == Some(current_session_id)
}

fn should_skip_process(
    process_guard: &ProcessGuardSettings,
    process_id: u32,
    process_name: &str,
    current_process_id: u32,
    focus_protected: bool,
) -> bool {
    skip_priority_target(process_id, current_process_id)
        || process_guard.excludes(process_name)
        || focus_protected
}

pub(crate) fn focus_and_launch_profile_eligible(process_id: u32, creation_time: u64) -> bool {
    process_age(process_id, creation_time).is_some_and(|age| {
        process_age_in_focus_and_launch_window(age, FOCUS_AND_LAUNCH_PROFILE_WINDOW)
    })
}

/// Adaptive Processor Power demand can use a count estimate. Never use it to authorize placement.
pub(crate) fn logical_processors() -> Vec<LogicalProcessorInfo> {
    demand_processors(&ObservationSources::default())
}

fn demand_processors(reads: &ObservationSources) -> Vec<LogicalProcessorInfo> {
    if let Ok(topology) = (reads.cpu_topology)() {
        let processors = cpu_allocation::logical_processors_for_group_zero(&topology);
        if !processors.is_empty() {
            return processors;
        }
    }
    (0..(reads.logical_processor_count)().clamp(1, 64))
        .map(|index| LogicalProcessorInfo {
            index,
            core_index: index,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        })
        .collect()
}

#[cfg(test)]
mod tests;
