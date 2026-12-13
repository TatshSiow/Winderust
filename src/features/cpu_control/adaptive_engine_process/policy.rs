use super::*;
use crate::features::priority_control::skip_priority_target;

pub(super) fn percent_tenths(usage: f32) -> u16 {
    (usage.clamp(0.0, 100.0) * 10.0).round() as u16
}

pub(super) fn should_skip_foreground_process(
    process_id: u32,
    foreground_process_id: Option<u32>,
    foreground_process_group_ids: &BTreeSet<u32>,
) -> bool {
    foreground_process_id.is_some_and(|id| id == process_id)
        || foreground_process_group_ids.contains(&process_id)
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

pub(super) fn should_skip_process(
    process_guard: &ProcessGuardSettings,
    process_id: u32,
    process_name: &str,
    current_process_id: u32,
    focus_protected: bool,
    excluded_process_id: Option<u32>,
) -> bool {
    skip_priority_target(process_id, current_process_id)
        || excluded_process_id == Some(process_id)
        || process_guard.excludes(process_name)
        || focus_protected
}

pub(super) fn cpu_pressure_restraint_should_run(
    settings: &AdaptiveEngineProcessSettings,
    foreground_cpu_usage_percent: Option<f32>,
    total_cpu_usage_percent: Option<f32>,
) -> bool {
    if !settings.cpu_pressure_restraint_enabled
        && !settings.background_processor_limit_enabled()
        && !settings.dynamic_resource_zones_enabled
    {
        return false;
    }
    cpu_pressure_reaches(
        settings.pressure_source,
        foreground_cpu_usage_percent,
        total_cpu_usage_percent,
        settings.pressure_thresholds(),
    )
}

pub(super) fn cpu_pressure_above_recovery_threshold(
    settings: &AdaptiveEngineProcessSettings,
    foreground_cpu_usage_percent: Option<f32>,
    total_cpu_usage_percent: Option<f32>,
) -> bool {
    let (system_trigger, foreground_trigger) = settings.pressure_thresholds();
    // A recovery threshold saturated at zero still requires observed CPU activity.
    let active_usage = |usage: Option<f32>| usage.filter(|&usage| usage > 0.0);
    cpu_pressure_reaches(
        settings.pressure_source,
        active_usage(foreground_cpu_usage_percent),
        active_usage(total_cpu_usage_percent),
        (
            system_trigger.saturating_sub(RECOVERY_BAND_PERCENT),
            foreground_trigger.saturating_sub(RECOVERY_BAND_PERCENT),
        ),
    )
}

pub(super) fn pressure_gate_changed(
    previous: &AdaptiveEngineProcessSettings,
    next: &AdaptiveEngineProcessSettings,
) -> bool {
    previous.pressure_source != next.pressure_source
        || previous.pressure_thresholds() != next.pressure_thresholds()
}

fn cpu_pressure_reaches(
    source: AdaptivePressureSource,
    foreground_usage: Option<f32>,
    system_usage: Option<f32>,
    (system_threshold, foreground_threshold): (u8, u8),
) -> bool {
    let foreground_high =
        foreground_usage.is_some_and(|usage| usage >= f32::from(foreground_threshold));
    let system_high = system_usage.is_some_and(|usage| usage >= f32::from(system_threshold));
    match source {
        AdaptivePressureSource::Either => foreground_high || system_high,
        AdaptivePressureSource::System => system_high,
        AdaptivePressureSource::Foreground => foreground_high,
        AdaptivePressureSource::Both => foreground_high && system_high,
    }
}

pub(super) fn cpu_allocation_method(settings: &AdaptiveEngineProcessSettings) -> CpuAllocationMode {
    match settings.cpu_allocation_method {
        CpuAllocationMethod::CpuSetsSoft => CpuAllocationMode::SoftCpuSets,
        CpuAllocationMethod::ProcessorAffinityHard if settings.preserve_custom_affinity => {
            CpuAllocationMode::PreserveHardAffinity
        }
        CpuAllocationMethod::ProcessorAffinityHard => CpuAllocationMode::HardAffinity,
        CpuAllocationMethod::ReduceAffinity => CpuAllocationMode::ReduceAffinity {
            processors_to_remove: settings.processors_to_remove,
            preserve_custom_affinity: settings.preserve_custom_affinity,
        },
    }
}

pub(super) fn adaptive_engine_process_process_decision(
    settings: &AdaptiveEngineProcessSettings,
    tier: AdaptiveEngineProcessTier,
) -> AdaptiveEngineProcessDecision {
    if settings.background_processor_limit_enabled()
        && tier == AdaptiveEngineProcessTier::Background
    {
        AdaptiveEngineProcessDecision::LimitProcessors
    } else {
        AdaptiveEngineProcessDecision::LowerPriority
    }
}

pub(super) fn adaptive_engine_process_candidate(
    process_id: u32,
    process: &AdaptiveEngineProcessProcess,
    decision: AdaptiveEngineProcessDecision,
) -> AdaptiveEngineProcessCandidate {
    AdaptiveEngineProcessCandidate {
        process_id,
        decision,
        usage_tenths: process.last_usage_tenths,
        score: candidate_score(
            process.last_usage_tenths.unwrap_or_default(),
            process.selected,
        ),
    }
}

pub(super) fn candidate_score(usage_tenths: u16, selected: bool) -> u32 {
    u32::from(usage_tenths) + u32::from(selected) * SELECTION_STICKINESS_TENTHS
}

pub(super) fn select_adaptive_engine_process_candidates(
    mut candidates: Vec<AdaptiveEngineProcessCandidate>,
    maximum_restrained_apps: u8,
    limit_background_processors: bool,
    zone_threshold: Option<u8>,
) -> Vec<AdaptiveEngineProcessCandidate> {
    candidates.retain(|candidate| {
        (limit_background_processors
            && candidate.decision == AdaptiveEngineProcessDecision::LimitProcessors)
            || zone_threshold.is_some_and(|threshold| {
                fresh_background_competition(candidate.usage_tenths, threshold)
            })
    });
    // The process catalog supplies one candidate per PID, so ties have a total
    // order. Only the selected prefix needs to be ordered for placement.
    let rank = |left: &AdaptiveEngineProcessCandidate, right: &AdaptiveEngineProcessCandidate| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.process_id.cmp(&right.process_id))
    };
    let limit = usize::from(maximum_restrained_apps.max(1));
    if candidates.len() <= 2 * limit {
        candidates.sort_unstable_by(rank);
    } else if !candidates.is_sorted_by(|a, b| rank(a, b).is_le()) {
        if candidates.is_sorted_by(|a, b| rank(a, b).is_ge()) {
            candidates.reverse();
        } else {
            let (winners, _, _) = candidates.select_nth_unstable_by(limit, rank);
            winners.sort_unstable_by(rank);
        }
    }
    candidates.truncate(limit);
    candidates
}

#[derive(Default)]
pub(super) struct BackgroundPlacement {
    pub(super) limits: Vec<CpuAllocationTarget>,
    pub(super) zones: Vec<CpuAllocationTarget>,
}

pub(super) fn plan_background_placement(
    settings: &AdaptiveEngineProcessSettings,
    candidates: Vec<AdaptiveEngineProcessCandidate>,
    processes: &BTreeMap<u32, (&ProcessInfo, AdaptiveEngineProcessTier)>,
    tracked: &mut BTreeMap<u32, AdaptiveEngineProcessProcess>,
    limit: Option<&CpuSelection>,
    zone: Option<&CpuSelection>,
) -> BackgroundPlacement {
    let threshold = settings.background_app_cpu_threshold_percent;
    let selected = select_adaptive_engine_process_candidates(
        candidates,
        settings.maximum_restrained_apps,
        limit.is_some(),
        zone.map(|_| threshold),
    );
    // Scoring has consumed the previous selection. Keep the cooldown clock for
    // recovering processes and mark this pass's winners directly below.
    for state in tracked.values_mut() {
        if state.active_since.is_some() && state.below_since.is_none() {
            state.selected = false;
        }
    }
    let mut placement = BackgroundPlacement::default();
    for candidate in selected {
        let Some((process, _)) = processes.get(&candidate.process_id) else {
            continue;
        };
        let Some(state) = tracked.get_mut(&candidate.process_id) else {
            continue;
        };
        // The CPU sample stored this pass's verified path. Never pair it with
        // another generation of the same PID.
        if process.creation_time != Some(state.creation_time) {
            continue;
        }
        state.selected = true;
        let target = |mode, selection: &CpuSelection| CpuAllocationTarget {
            process_id: candidate.process_id,
            process_name: process.name.clone(),
            executable_path: state.executable_path.clone(),
            mode,
            selection: selection.clone(),
            creation_time: state.creation_time,
        };
        if let Some(selection) =
            limit.filter(|_| candidate.decision == AdaptiveEngineProcessDecision::LimitProcessors)
        {
            placement
                .limits
                .push(target(cpu_allocation_method(settings), selection));
        }
        if let Some(selection) =
            zone.filter(|_| fresh_background_competition(candidate.usage_tenths, threshold))
        {
            placement
                .zones
                .push(target(CpuAllocationMode::SoftCpuSets, selection));
        }
    }
    placement
}

pub(super) fn select_restraint_candidates(
    mut candidates: Vec<(u32, Instant, ProcessControlTarget)>,
    priority_limit: Option<usize>,
    mut eligible: impl FnMut(&ProcessControlTarget) -> bool,
) -> Vec<(Instant, ProcessControlTarget)> {
    // A rejected preflight must leave the slot available to the next candidate.
    // Placement-only restraints are capped later by the allocation coordinator.
    candidates.sort_unstable_by_key(|(score, _, target)| (Reverse(*score), target.id));
    candidates
        .into_iter()
        .filter(|(_, _, target)| eligible(target))
        .take(priority_limit.unwrap_or(usize::MAX))
        .map(|(_, sampled_at, target)| (sampled_at, target))
        .collect()
}

pub(super) fn saved_processor_selection_error(
    selection: BackgroundProcessorSelection,
    specific_processors: &CpuSelection,
    topology: Result<&CpuTopology, &str>,
) -> Option<String> {
    let topology = match topology {
        Ok(topology) => topology,
        Err(error) => return Some(error.to_owned()),
    };
    if selection == BackgroundProcessorSelection::Custom {
        return specific_processors
            .resolve_group_zero(topology)
            .err()
            .map(|error| error.to_string());
    }
    None
}

pub(super) fn selected_background_processor_mask(
    processors: &[LogicalProcessorInfo],
    selection: BackgroundProcessorSelection,
    specific_processors: &CpuSelection,
    topology: &CpuTopology,
) -> Option<u64> {
    let all_mask = cpu_allocation::logical_processor_mask(processors);
    let no_smt_mask = cpu_allocation::logical_processor_no_smt_mask(processors);
    let kind_mask = |kind| cpu_allocation::logical_processor_kind_mask(processors, kind);
    let mask = match selection {
        BackgroundProcessorSelection::LeastUsed
        | BackgroundProcessorSelection::LeastUsedPerformanceCores
        | BackgroundProcessorSelection::LeastUsedEfficiencyCores => return None,
        BackgroundProcessorSelection::PerformanceCores => {
            kind_mask(LogicalProcessorKind::Performance)
        }
        BackgroundProcessorSelection::EfficiencyCores => {
            kind_mask(LogicalProcessorKind::Efficiency)
        }
        BackgroundProcessorSelection::AllCoresNoSmt => no_smt_mask,
        BackgroundProcessorSelection::PerformanceCoresNoSmt => {
            kind_mask(LogicalProcessorKind::Performance) & no_smt_mask
        }
        BackgroundProcessorSelection::Custom => {
            let mask = specific_processors.resolve_group_zero(topology).ok()?;
            if mask & !all_mask != 0 {
                return None;
            }
            mask
        }
    };
    (mask != 0 && mask != all_mask).then_some(mask)
}

pub(super) fn load_aware_limited_core_mask(
    processors: &[LogicalProcessorInfo],
    usages: &[f32],
    percent: u8,
    kind: Option<LogicalProcessorKind>,
) -> Option<u64> {
    let mut candidates = processors
        .iter()
        .filter(|processor| kind.is_none_or(|kind| processor.kind == kind))
        .filter(|processor| processor.index < usages.len() && processor.index < u64::BITS as usize)
        .map(|processor| (processor.index, usages[processor.index]))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return None;
    }

    candidates.sort_by(|(left_index, left_usage), (right_index, right_usage)| {
        left_usage
            .total_cmp(right_usage)
            .then_with(|| left_index.cmp(right_index))
    });
    let limit = (candidates.len() * usize::from(percent.clamp(1, 100)))
        .div_ceil(100)
        .clamp(1, candidates.len());
    let mask = candidates
        .into_iter()
        .take(limit)
        .fold(0_u64, |mask, (index, _usage)| mask | (1_u64 << index));
    (mask != 0).then_some(mask)
}

pub(super) fn average_masked_core_load(mask: u64, usages: &[f32]) -> Option<f32> {
    let mut total = 0.0;
    let mut count = 0usize;
    for (index, usage) in usages.iter().enumerate() {
        if index < u64::BITS as usize && (mask & (1_u64 << index)) != 0 {
            total += *usage;
            count += 1;
        }
    }
    (count > 0).then_some(total / count as f32)
}

pub(super) fn dynamic_background_zone_percent(foreground_percent: u8) -> u8 {
    100_u8.saturating_sub(foreground_percent.min(99)).max(1)
}

pub(super) fn dynamic_resource_zone_masks(
    all_mask: u64,
    background_mask: u64,
) -> Option<(u64, u64)> {
    let background_mask = background_mask & all_mask;
    let foreground_mask = all_mask & !background_mask;
    (foreground_mask != 0 && background_mask != 0).then_some((foreground_mask, background_mask))
}

pub(crate) fn focus_and_launch_profile_eligible(process_id: u32, creation_time: u64) -> bool {
    process_age(process_id, creation_time).is_some_and(|age| {
        process_age_in_focus_and_launch_window(age, FOCUS_AND_LAUNCH_PROFILE_WINDOW)
    })
}

pub(super) fn process_age_in_focus_and_launch_window(
    age: Duration,
    profile_window: Duration,
) -> bool {
    age <= profile_window
}

// Hold/recovery eligibility alone is not evidence of current competing demand.
pub(super) fn fresh_background_competition(usage_tenths: Option<u16>, threshold: u8) -> bool {
    usage_tenths.is_some_and(|usage| usage > 0 && usage >= u16::from(threshold) * 10)
}
