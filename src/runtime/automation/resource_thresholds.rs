//! Gather only the evidence requested by Resource Thresholds for this worker pass.
use crate::{
    config::{ProcessGuardSettings, ResourceThresholdsSettings},
    cpu::process_cpu_usage_batch,
    features::watchdog::resource_thresholds::{
        needs_physical_memory, needs_working_sets, Executables, Readings, ResourceThresholdsEvent,
        ResourceThresholdsPolicy,
    },
    foreground::{sample_process_resources, ProcessResourceSampling},
    process_values::ResourceThresholdsSnapshot,
    runtime::observations::{CycleObservations, ExecutableObservations},
};
use std::time::Instant;

#[derive(Default)]
pub(super) struct ResourceThresholdsManager {
    pub(super) policy: ResourceThresholdsPolicy,
}

impl ResourceThresholdsManager {
    pub(crate) fn update(
        &mut self,
        settings: &ResourceThresholdsSettings,
        guard: &ProcessGuardSettings,
        enabled: bool,
        observations: &mut CycleObservations,
    ) -> (ResourceThresholdsSnapshot, Vec<ResourceThresholdsEvent>) {
        let plan = match self.policy.prepare(settings, guard, enabled) {
            Ok(plan) => plan,
            Err(snapshot) => return (snapshot, Vec::new()),
        };
        let reads = observations.priority_target_reads();
        let own_pid = observations.current_process_id();
        let executables = Executables {
            identity: ExecutableObservations,
            verified_match: crate::foreground::process_matches_executable_path,
        };
        let processes = match observations
            .processes_for_path_matching(|row| plan.needs_path(row, &executables.identity))
        {
            Ok(processes) => processes,
            Err(error) => return (self.policy.unavailable(settings, error), Vec::new()),
        };
        let candidates = plan.select(&processes, reads.helper, &executables);
        let sampling = if needs_working_sets(settings) {
            ProcessResourceSampling::CpuAndMemory
        } else {
            ProcessResourceSampling::CpuOnly
        };
        let samples = sample_process_resources(candidates.processes(), sampling);
        let total_memory = needs_physical_memory(settings, &samples)
            .then(|| crate::backend::dashboard_metrics::sample_memory_usage().total_physical_bytes)
            .flatten();
        self.policy.evaluate_catalog(
            settings,
            candidates,
            Readings {
                samples: &samples,
                total_memory,
                now: Instant::now(),
                own_pid,
            },
            &executables,
            process_cpu_usage_batch(),
        )
    }
}

#[cfg(test)]
mod tests;
