//! Sampling and qualification for independent placement and CPU Pressure Restraint.

use super::*;
use crate::runtime::observations::ExecutableObservations;

pub(super) struct CandidateRules<'a> {
    pub(super) settings: &'a AdaptiveEngineProcessSettings,
    pub(super) thresholds: BackgroundThresholds,
    pub(super) process_guard: &'a ProcessGuardSettings,
    pub(super) explicit_cpu_allocation_rules: &'a [&'a [CpuAllocationRule]],
    pub(super) exact_paths_required: bool,
    pub(super) independent_placement_applies: bool,
    pub(super) audio_process_ids: Option<&'a BTreeSet<u32>>,
}

#[derive(Default)]
pub(super) struct CandidateSamples {
    pub(super) placement: Vec<AdaptiveEngineProcessCandidate>,
    pub(super) restraint: Vec<(u32, Instant, ProcessControlTarget)>,
}

impl AdaptiveEngineProcessManager {
    pub(super) fn sample_candidates(
        &mut self,
        rules: CandidateRules<'_>,
        processes: &mut BTreeMap<u32, (&ProcessInfo, AdaptiveEngineProcessTier)>,
        executable_paths: &mut BTreeMap<u32, String>,
        priority_efficiency_controller: &PriorityEfficiencyController,
        cpu_allocation_coordinator: &CpuAllocationCoordinator,
        mut sample_process_cpu: impl FnMut(u32) -> Option<(ProcessCpuSample, u64)>,
    ) -> CandidateSamples {
        let CandidateRules {
            settings,
            thresholds,
            process_guard,
            explicit_cpu_allocation_rules,
            exact_paths_required,
            independent_placement_applies,
            audio_process_ids,
        } = rules;
        let placement_only = settings.placement_only_restraint_enabled();
        let mut samples = CandidateSamples::default();
        // This pass already has an ordered PID index. Keep only actionable entries
        // so skipped targets lose their CPU history without building a second set.
        processes.retain(|process_id, &mut (process, tier)| {
            if tier == AdaptiveEngineProcessTier::VisibleWindow {
                return false;
            }
            let mut observed_sample = None;
            let Some(executable_path) =
                cached_executable_path_with(*process_id, executable_paths, || {
                    if exact_paths_required || process.image_path.is_some() {
                        return verified_process_executable_path(process);
                    }
                    let (path, sample) = observed_process_executable_path_and_cpu(process)?;
                    observed_sample = Some(sample);
                    Some(Cow::Owned(path))
                })
            else {
                return false;
            };
            if exact_paths_required
                && settings.excludes_executable_path(executable_path, &ExecutableObservations)
            {
                return false;
            }
            // CPU counters belong to the same generation as the catalog path. The
            // controller checks both again on its handle before writing process state.
            let sample = observed_sample
                .or_else(|| sample_process_cpu(*process_id))
                .filter(|(_, creation_time)| Some(*creation_time) == process.creation_time);
            let decision = self.update_adaptive_engine_process_sample(
                *process_id,
                executable_path,
                settings,
                thresholds,
                tier,
                sample,
            );
            let Some(state) = self.tracked_processes.get_mut(process_id) else {
                return true;
            };
            if let Some(decision) = decision.filter(|_| {
                independent_placement_applies
                    && tier == AdaptiveEngineProcessTier::Background
                    && !cpu_allocation::contains_process(
                        explicit_cpu_allocation_rules,
                        executable_path,
                    )
            }) {
                samples.placement.push(adaptive_engine_process_candidate(
                    *process_id,
                    state,
                    decision,
                ));
            }
            let pressure_sample = sample
                .zip(state.last_usage_tenths)
                .filter(|_| audio_process_ids.is_some_and(|playing| !playing.contains(process_id)));
            let Some(((sample, creation_time), usage)) = pressure_sample else {
                state.pressure_restraint.reset();
                return true;
            };
            if priority_efficiency_controller.adaptive_restraint_restore_pending(
                *process_id,
                creation_time,
                Path::new(executable_path),
            ) {
                state.pressure_restraint.reset();
                return true;
            }
            if placement_only
                && state.pressure_restraint.is_selected()
                && cpu_allocation_coordinator
                    .verified_adaptive_episode_placement(&ProcessTargetKey::new(
                        *process_id,
                        creation_time,
                        Path::new(executable_path),
                    ))
                    .is_none()
            {
                state.pressure_restraint.reset();
            }
            if state
                .pressure_restraint
                .qualifies(settings, thresholds, sample.sampled_at, usage)
            {
                let selected = state.pressure_restraint.is_selected();
                let score = candidate_score(usage, selected);
                samples.restraint.push((
                    score,
                    sample.sampled_at,
                    ProcessControlTarget::automatic(
                        *process_id,
                        process.name.clone(),
                        PathBuf::from(executable_path),
                        creation_time,
                    )
                    .with_process_guard(process_guard),
                ));
            }
            true
        });
        self.tracked_processes
            .retain(|process_id, _| processes.contains_key(process_id));
        samples
    }
}
