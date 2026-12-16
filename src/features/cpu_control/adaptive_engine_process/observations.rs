//! Gather the application observations used by the current Adaptive Engine pass.

use super::*;
use crate::runtime::observations::ExecutableObservations;

pub(super) fn foreground_zone_processes<'a>(
    processes: &'a [ProcessInfo],
    foreground_group: &BTreeSet<u32>,
) -> Vec<&'a ProcessInfo> {
    if foreground_group.is_empty() || processes.is_empty() {
        return Vec::new();
    }
    let mut members = Vec::with_capacity(foreground_group.len());
    // Like the catalog's PID index, keep the last observation for each PID.
    // Stable ordering preserves that choice among duplicate rows.
    members.extend(
        processes
            .iter()
            .rev()
            .filter(|process| foreground_group.contains(&process.id)),
    );
    members.sort_by_key(|process| process.id);
    members.dedup_by_key(|process| process.id);
    members
}

pub(super) struct ProcessExclusions<'a> {
    pub(super) settings: &'a AdaptiveEngineProcessSettings,
    pub(super) exact_paths_required: bool,
    name_exclusions_enabled: bool,
}

impl<'a> ProcessExclusions<'a> {
    pub(super) fn new(settings: &'a AdaptiveEngineProcessSettings) -> Self {
        let exact_paths_required = settings.custom_rules.iter().any(|rule| {
            rule.enabled
                && rule
                    .selector
                    .exact_path()
                    .is_some_and(|path| Path::new(path.trim()).is_absolute())
        });
        let name_exclusions_enabled = settings
            .custom_rules
            .iter()
            .any(|rule| rule.enabled && rule.selector.exact_path().is_none());
        Self {
            settings,
            exact_paths_required,
            name_exclusions_enabled,
        }
    }

    pub(super) fn excludes_name(&self, process: &ProcessInfo) -> bool {
        self.name_exclusions_enabled
            && self
                .settings
                .excludes_executable_name(&process.name, &ExecutableObservations)
    }

    pub(super) fn processes(
        &self,
        observations: &mut CycleObservations,
    ) -> Result<Arc<[ProcessInfo]>, String> {
        if self.exact_paths_required {
            observations.processes_with_paths()
        } else {
            observations.processes()
        }
    }
}

pub(super) struct PressureObservation {
    pub(super) foreground_processes: Arc<[ProcessInfo]>,
    pub(super) foreground_group: BTreeSet<u32>,
    pub(super) foreground_cpu_usage_percent: Option<f32>,
    pub(super) foreground_changed: bool,
    pub(super) background_catalog: Option<Arc<[ProcessInfo]>>,
    pub(super) visible_window_process_group_ids: BTreeSet<u32>,
    pub(super) executable_paths: BTreeMap<u32, String>,
}

impl AdaptiveEngineProcessManager {
    pub(super) fn observe_pressure(
        &mut self,
        exclusions: &ProcessExclusions<'_>,
        foreground_id: u32,
        total_cpu_usage_percent: Option<f32>,
        cpu_allocation_coordinator: &CpuAllocationCoordinator,
        observations: &mut CycleObservations,
    ) -> Result<PressureObservation, (&'static str, Option<String>)> {
        let settings = exclusions.settings;
        let system_pressure_started =
            cpu_pressure_restraint_should_run(settings, None, total_cpu_usage_percent);
        let system_pressure_held = !system_pressure_started
            && self.can_hold_background_pressure(settings)
            && cpu_pressure_above_recovery_threshold(settings, None, total_cpu_usage_percent);
        // With only system pressure enabled, a quiet cycle cannot admit any new targets.
        // Leave shared observations untouched so Adaptive Processor Power can sample independently.
        let quiet_system_only = settings.pressure_source == AdaptivePressureSource::System
            && !settings.dynamic_resource_zones_enabled
            && !self.background_pressure_active
            && total_cpu_usage_percent.is_some_and(|usage| {
                (0.0..f32::from(settings.pressure_thresholds().0)).contains(&usage)
            })
            && !cpu_allocation_coordinator.needs_topology_observation()
            && !cpu_allocation_coordinator.has_adaptive_child_affinity_candidates();
        let (foreground_processes, foreground_workload) = if quiet_system_only {
            (Arc::from([]), Arc::default())
        } else {
            // A system-pressure catalog already contains the foreground ancestry.
            let foreground_processes = if system_pressure_started || system_pressure_held {
                exclusions.processes(observations)
            } else {
                observations.foreground_process_ancestry(foreground_id)
            }
            .map_err(|error| {
                let reason = if system_pressure_held {
                    "process list unavailable"
                } else {
                    "foreground app is unknown"
                };
                (reason, Some(error))
            })?;
            let foreground_workload = observations.adaptive_workload(&foreground_processes);
            if foreground_workload.is_empty() {
                return Err(("foreground app is unknown", None));
            }
            (foreground_processes, foreground_workload)
        };
        let foreground_cpu_usage_percent = if settings.pressure_source
            != AdaptivePressureSource::System
            || settings.dynamic_resource_zones_enabled
        {
            observations.foreground_cpu_usage(
                &mut self.foreground_cpu_history,
                Arc::clone(&foreground_workload),
            )
        } else {
            self.foreground_cpu_history = ForegroundCpuHistory::default();
            None
        };
        let background_pressure_triggered = self.update_background_pressure(
            settings,
            foreground_cpu_usage_percent,
            total_cpu_usage_percent,
        );
        let background_observations = if background_pressure_triggered {
            let processes = exclusions
                .processes(observations)
                .map_err(|error| ("process list unavailable", Some(error)))?;
            let windows = observations
                .visible_window_process_ids()
                .map_err(|_| ("visible windows are unavailable", None))?;
            Some((processes, windows))
        } else {
            None
        };
        let processes = background_observations
            .as_ref()
            .map_or(&[][..], |(processes, _)| processes.as_ref());
        let foreground_group = if !background_pressure_triggered {
            BTreeSet::new()
        } else if std::ptr::eq(processes, foreground_processes.as_ref()) {
            foreground_workload.keys().copied().collect()
        } else {
            let group = foreground_process_group_ids(processes, Some(foreground_id));
            // A new child or reused PID in the full scan invalidates the sampled workload.
            if group.len() != foreground_workload.len()
                || foreground_workload.iter().any(|(&id, &creation)| {
                    !group.contains(&id)
                        || !processes.iter().any(|process| {
                            process.id == id && process.creation_time == Some(creation)
                        })
                })
            {
                return Err(("foreground app is unknown", None));
            }
            group
        };
        let mut executable_paths = BTreeMap::new();
        let visible_window_process_group_ids = background_observations
            .as_ref()
            .map(|(_, windows)| {
                visible_window_group_ids(
                    observations,
                    processes,
                    &foreground_group,
                    windows,
                    &mut executable_paths,
                )
            })
            .unwrap_or_default();
        let foreground_changed = self.allocation_foreground.as_ref() != Some(&foreground_workload);
        self.refresh_allocation_settings(settings, foreground_workload, foreground_changed);
        Ok(PressureObservation {
            foreground_processes,
            foreground_group,
            foreground_cpu_usage_percent,
            foreground_changed,
            background_catalog: background_observations.map(|(processes, _)| processes),
            visible_window_process_group_ids,
            executable_paths,
        })
    }

    fn refresh_allocation_settings(
        &mut self,
        settings: &AdaptiveEngineProcessSettings,
        foreground_workload: AdaptiveWorkload,
        foreground_changed: bool,
    ) {
        let placement_only = settings.placement_only_restraint_enabled();
        if let Some(previous) = self.allocation_settings.as_mut() {
            if previous.placement_only_restraint_enabled() != placement_only
                || previous.cpu_pressure_restraint_enabled
                    != settings.cpu_pressure_restraint_enabled
                || previous.background_app_cpu_threshold_percent
                    != settings.background_app_cpu_threshold_percent
                || previous.foreground_or_system_cpu_threshold_percent
                    != settings.foreground_or_system_cpu_threshold_percent
                || previous.reaction_time_ms != settings.reaction_time_ms
                || previous.restraint_trigger_time_ms != settings.restraint_trigger_time_ms
                || previous.pause_restraint_when_idle != settings.pause_restraint_when_idle
                || previous.protect_non_normal_priority != settings.protect_non_normal_priority
                || previous.restraint_idle_timeout_seconds
                    != settings.restraint_idle_timeout_seconds
                || previous.minimum_restraint_time_ms != settings.minimum_restraint_time_ms
                || previous.cpu_recovery_threshold_percent
                    != settings.cpu_recovery_threshold_percent
                || previous.cpu_recovery_time_seconds != settings.cpu_recovery_time_seconds
            {
                for process in self.tracked_processes.values_mut() {
                    process.pressure_restraint = PressureRestraintEpisode::default();
                }
            } else if pressure_gate_changed(previous, settings) {
                for process in self.tracked_processes.values_mut() {
                    process.pressure_restraint.hot_since = None;
                    process.pressure_restraint.below_since = None;
                }
            }
            // Changes to restraint-only controls do not reset CPU placement selections.
            previous.restraint_trigger_time_ms = settings.restraint_trigger_time_ms;
            previous.pause_restraint_when_idle = settings.pause_restraint_when_idle;
            previous.protect_focused_app = settings.protect_focused_app;
            previous.protect_focused_children = settings.protect_focused_children;
            previous.protect_non_normal_priority = settings.protect_non_normal_priority;
            previous.restraint_idle_timeout_seconds = settings.restraint_idle_timeout_seconds;
            previous.maximum_restraint_time_ms = settings.maximum_restraint_time_ms;
            previous.restraint_priority = settings.restraint_priority;
            if previous.pressure_thresholds() == settings.pressure_thresholds() {
                previous.foreground_cpu_threshold_percent =
                    settings.foreground_cpu_threshold_percent;
            }
        }
        if self.allocation_settings.as_ref() != Some(settings) || foreground_changed {
            self.invalidate_allocation_selection();
            self.allocation_settings = Some(settings.clone());
            self.allocation_foreground = Some(foreground_workload);
        }
    }
}
