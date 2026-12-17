//! Gather the application observations used by the current Adaptive Engine pass.

use super::*;
use crate::config::AdaptivePressureSource;
use crate::runtime::observations::ExecutableObservations;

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
        let catalog = pressure_catalog(
            settings,
            total_cpu_usage_percent,
            self.background_pressure_active,
            self.allocation_settings.as_ref(),
        );
        let quiet_system_only = catalog == PressureCatalog::Quiet
            && !cpu_allocation_coordinator.needs_topology_observation()
            && !cpu_allocation_coordinator.has_adaptive_child_affinity_candidates();
        let (foreground_processes, foreground_workload) = if quiet_system_only {
            (Arc::from([]), Arc::default())
        } else {
            // A system-pressure catalog already contains the foreground ancestry.
            let foreground_processes =
                if matches!(catalog, PressureCatalog::Triggered | PressureCatalog::Held) {
                    exclusions.processes(observations)
                } else {
                    observations.foreground_process_ancestry(foreground_id)
                }
                .map_err(|error| {
                    let reason = if catalog == PressureCatalog::Held {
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
            let window_ids = observations
                .visible_window_process_ids()
                .map_err(|_| ("visible windows are unavailable", None))?;
            Some((processes, window_ids))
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
            .map(|(_, window_ids)| {
                visible_window_group_ids(
                    observations,
                    processes,
                    &foreground_group,
                    window_ids,
                    &mut executable_paths,
                )
            })
            .unwrap_or_default();
        let foreground_changed = self.allocation_foreground.as_ref() != Some(&foreground_workload);
        if refresh_allocation_settings(
            &mut self.allocation_settings,
            &mut self.tracked_processes,
            settings,
            foreground_changed,
        ) {
            self.invalidate_allocation_selection();
            self.allocation_foreground = Some(foreground_workload);
        }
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
}
