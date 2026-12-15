//! Shared catalog guards and role-specific checks for one observed generation.

use super::*;
use crate::runtime::observations::ExecutableObservations;

pub(super) struct ProcessEligibility<'a> {
    pub(super) process_guard: &'a ProcessGuardSettings,
    pub(super) current_process_id: u32,
    pub(super) current_session_id: u32,
    pub(super) running_app: &'a RunningAppSelection,
    pub(super) allow_cross_session_process_control: bool,
    pub(super) explicit_cpu_allocation_rules: &'a [&'a [CpuAllocationRule]],
    pub(super) exclusions: &'a ProcessExclusions<'a>,
    pub(super) service_process_ids: Option<&'a BTreeSet<u32>>,
}

impl ProcessEligibility<'_> {
    fn admits(&self, process: &ProcessInfo) -> bool {
        process.is_critical == Some(false)
            && process.can_set_information
            && !self.running_app.excludes(
                process.id,
                process.creation_time,
                process.image_path.as_deref(),
            )
            && !self.service_process_ids.is_some_and(|ids| {
                process.session_id.is_none_or(|id| id == 0)
                    || process.is_service_account == Some(true)
                    || ids.contains(&process.id)
            })
    }

    pub(super) fn restore_child_affinity(
        &self,
        catalog: &[ProcessInfo],
        cpu_allocation_coordinator: &mut CpuAllocationCoordinator,
        action_log: &mut ActionLog,
        failures: &mut PriorityFailures,
    ) {
        let release = cpu_allocation_coordinator.restore_adaptive_child_affinity(
            catalog,
            self.process_guard,
            |process, path| {
                let path = path.to_string_lossy();
                self.admits(process)
                    && !self.exclusions.excludes_name(process)
                    && !should_skip_process(
                        self.process_guard,
                        process.id,
                        &process.name,
                        self.current_process_id,
                        false,
                    )
                    && !self
                        .exclusions
                        .settings
                        .excludes_executable_path(&path, &ExecutableObservations)
                    && !cpu_allocation::contains_process(self.explicit_cpu_allocation_rules, &path)
            },
            self.allow_cross_session_process_control,
        );
        cpu_allocation::record_cpu_allocation_restorations(
            release.restored_owners,
            "restored original affinity for a child of a restricted process",
            action_log,
        );
        for failure in release.failures {
            failures.record_control_error(
                "Restore inherited processor affinity",
                failure.process_id,
                &failure.process_name,
                failure.error,
                action_log,
            );
        }
    }

    pub(super) fn restraint_catalog<'p>(
        &self,
        processes: &'p [ProcessInfo],
        foreground_id: u32,
        foreground_group: &BTreeSet<u32>,
        visible_window_process_group_ids: &BTreeSet<u32>,
        cpu_pressure_restraint_applies: bool,
    ) -> BTreeMap<u32, (&'p ProcessInfo, AdaptiveEngineProcessTier)> {
        let mut restrainable_processes = BTreeMap::new();
        for process in processes {
            let focused_workload =
                should_skip_foreground_process(process.id, Some(foreground_id), foreground_group);
            let protect_focus = if process.id == foreground_id {
                self.exclusions.settings.protect_focused_app
            } else {
                self.exclusions.settings.protect_focused_children
            };
            if !self.admits(process)
                || self.exclusions.excludes_name(process)
                || should_skip_process(
                    self.process_guard,
                    process.id,
                    &process.name,
                    self.current_process_id,
                    focused_workload && (protect_focus || !cpu_pressure_restraint_applies),
                )
            {
                continue;
            }

            if !self.allow_cross_session_process_control
                && process_session_id(process.id) != Some(self.current_session_id)
            {
                continue;
            }

            let tier = if focused_workload {
                AdaptiveEngineProcessTier::Focused
            } else if visible_window_process_group_ids.contains(&process.id) {
                AdaptiveEngineProcessTier::VisibleWindow
            } else {
                AdaptiveEngineProcessTier::Background
            };
            restrainable_processes.insert(process.id, (process, tier));
        }
        restrainable_processes
    }

    pub(super) fn foreground_zone_targets(
        &self,
        processes: &[ProcessInfo],
        foreground_id: u32,
        foreground_group: &BTreeSet<u32>,
        executable_paths: &mut BTreeMap<u32, String>,
        foreground_selection: &CpuSelection,
    ) -> Vec<CpuAllocationTarget> {
        let mut zone_foreground_targets = Vec::new();
        for process in foreground_zone_processes(processes, foreground_group) {
            if !self.admits(process)
                || self.exclusions.excludes_name(process)
                || !focus_process_priority_eligible(
                    self.process_guard,
                    process.id,
                    &process.name,
                    self.current_process_id,
                    self.current_session_id,
                )
            {
                continue;
            }
            let Some(executable_path) = cached_executable_path(process, executable_paths) else {
                continue;
            };
            if (self.exclusions.exact_paths_required
                && self
                    .exclusions
                    .settings
                    .excludes_executable_path(executable_path, &ExecutableObservations))
                || cpu_allocation::contains_process(
                    self.explicit_cpu_allocation_rules,
                    executable_path,
                )
            {
                continue;
            }
            let Some(creation_time) = process.creation_time else {
                continue;
            };
            zone_foreground_targets.push(CpuAllocationTarget {
                process_id: process.id,
                process_name: process.name.clone(),
                executable_path: executable_path.to_owned(),
                mode: CpuAllocationMode::SoftCpuSets,
                selection: foreground_selection.clone(),
                creation_time,
            });
        }
        if !zone_foreground_targets
            .iter()
            .any(|target| target.process_id == foreground_id)
        {
            zone_foreground_targets.clear();
        }
        zone_foreground_targets
    }
}
