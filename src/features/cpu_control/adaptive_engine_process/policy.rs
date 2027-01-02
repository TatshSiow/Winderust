use super::*;
use crate::cpu_topology::{ProcessorId, SavedSelectionError};

pub(crate) fn percent_tenths(usage: f32) -> u16 {
    (usage.clamp(0.0, 100.0) * 10.0).round() as u16
}

pub(crate) fn should_skip_foreground_process(
    process_id: u32,
    foreground_process_id: Option<u32>,
    foreground_process_group_ids: &BTreeSet<u32>,
) -> bool {
    foreground_process_id.is_some_and(|id| id == process_id)
        || foreground_process_group_ids.contains(&process_id)
}

pub(crate) fn cpu_pressure_restraint_should_run(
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

pub(crate) fn cpu_pressure_above_recovery_threshold(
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

pub(crate) fn pressure_gate_changed(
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

pub(crate) fn cpu_allocation_method(settings: &AdaptiveEngineProcessSettings) -> CpuAllocationMode {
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

pub(crate) fn adaptive_engine_process_process_decision(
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

pub(crate) fn adaptive_engine_process_candidate(
    process_id: u32,
    process: &TrackedProcess,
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

pub(crate) fn candidate_score(usage_tenths: u16, selected: bool) -> u32 {
    u32::from(usage_tenths) + u32::from(selected) * SELECTION_STICKINESS_TENTHS
}

pub(crate) fn select_adaptive_engine_process_candidates(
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
pub(crate) struct BackgroundPlacement {
    pub(crate) limits: Vec<CpuAllocationTarget>,
    pub(crate) zones: Vec<CpuAllocationTarget>,
}

pub(crate) fn plan_background_placement(
    settings: &AdaptiveEngineProcessSettings,
    candidates: Vec<AdaptiveEngineProcessCandidate>,
    processes: &BTreeMap<u32, (&ProcessInfo, AdaptiveEngineProcessTier)>,
    tracked: &mut BTreeMap<u32, TrackedProcess>,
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

pub(crate) fn saved_processor_selection_error(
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SoftPreviewError {
    DifferentMethod,
    NeedsLoad,
    Custom(SavedSelectionError),
    Empty,
    EntireLayout,
}

/// Hypothetical Soft membership only. Live Adaptive placement still requires group 0.
pub(crate) fn preview_soft_background(
    settings: &AdaptiveEngineProcessSettings,
    topology: &CpuTopology,
) -> Result<Vec<ProcessorId>, SoftPreviewError> {
    use BackgroundProcessorSelection as Choice;
    if settings.cpu_allocation_method != CpuAllocationMethod::CpuSetsSoft {
        return Err(SoftPreviewError::DifferentMethod);
    }
    let select = |kind: Option<LogicalProcessorKind>, no_smt: bool| {
        topology
            .classified_processors()
            // The verified core identity is its first logical processor.
            .filter(|(cpu, class)| {
                kind.is_none_or(|k| k == *class) && (!no_smt || cpu.id == cpu.core)
            })
            .map(|(cpu, _)| cpu.id)
            .collect::<Vec<_>>()
    };
    let members = match settings.background_processor_selection {
        Choice::LeastUsed
        | Choice::LeastUsedPerformanceCores
        | Choice::LeastUsedEfficiencyCores => {
            return Err(SoftPreviewError::NeedsLoad);
        }
        Choice::Custom => settings
            .specific_processors
            .resolve_processors(topology)
            .map_err(SoftPreviewError::Custom)?
            .to_vec(),
        Choice::PerformanceCores => select(Some(LogicalProcessorKind::Performance), false),
        Choice::EfficiencyCores => select(Some(LogicalProcessorKind::Efficiency), false),
        Choice::AllCoresNoSmt => select(None, true),
        Choice::PerformanceCoresNoSmt => select(Some(LogicalProcessorKind::Performance), true),
    };
    if members.is_empty() {
        Err(SoftPreviewError::Empty)
    } else if members.len() == topology.processors().len() {
        Err(SoftPreviewError::EntireLayout)
    } else {
        Ok(members)
    }
}

pub(crate) fn selected_background_processor_mask(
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

pub(crate) fn load_aware_limited_core_mask(
    processors: &[LogicalProcessorInfo],
    usages: &[f32],
    percent: u8,
    kind: Option<LogicalProcessorKind>,
) -> Option<u64> {
    let mut candidates = Vec::new();
    for processor in processors {
        if kind.is_some_and(|kind| processor.kind != kind) {
            continue;
        }
        // A missing reading must not shrink the pool or let a held mask bypass validation.
        let index = processor.index;
        let usage = *usages.get(index)?;
        if index >= u64::BITS as usize || !usage.is_finite() {
            return None;
        }
        candidates.push((index, usage));
    }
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

pub(crate) fn average_masked_core_load(mask: u64, usages: &[f32]) -> Option<f32> {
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

pub(crate) fn dynamic_background_zone_percent(foreground_percent: u8) -> u8 {
    100_u8.saturating_sub(foreground_percent.min(99)).max(1)
}

pub(crate) fn dynamic_resource_zone_masks(
    all_mask: u64,
    background_mask: u64,
) -> Option<(u64, u64)> {
    let background_mask = background_mask & all_mask;
    let foreground_mask = all_mask & !background_mask;
    (foreground_mask != 0 && background_mask != 0).then_some((foreground_mask, background_mask))
}

pub(crate) fn process_age_in_focus_and_launch_window(
    age: Duration,
    profile_window: Duration,
) -> bool {
    age <= profile_window
}

// Hold/recovery eligibility alone is not evidence of current competing demand.
pub(crate) fn fresh_background_competition(usage_tenths: Option<u16>, threshold: u8) -> bool {
    usage_tenths.is_some_and(|usage| usage > 0 && usage >= u16::from(threshold) * 10)
}

/// Priority consumes slots after successful preflight. Placement-only slots count
/// only once the coordinator confirms an effective assignment.
pub(crate) struct RestraintLimits {
    pub(crate) priority: Option<usize>,
    pub(crate) placement: Option<usize>,
}

impl RestraintLimits {
    pub(crate) fn for_settings(settings: &AdaptiveEngineProcessSettings) -> Self {
        let limit = usize::from(settings.maximum_restrained_apps.max(1));
        let placement_only = settings.placement_only_restraint_enabled();
        Self {
            priority: (!placement_only).then_some(limit),
            placement: placement_only.then_some(limit),
        }
    }
}

pub(crate) fn restraint_rank(score: u32, id: u32) -> (Reverse<u32>, u32) {
    (Reverse(score), id)
}

pub(crate) struct PressureDecision {
    pub(crate) active: bool,
    #[cfg(feature = "runtime-benchmark")]
    pub(crate) reason: &'static str,
}

pub(crate) fn pressure_decision(
    settings: &AdaptiveEngineProcessSettings,
    foreground_cpu_usage_percent: Option<f32>,
    total_cpu_usage_percent: Option<f32>,
    was_active: bool,
    previous: Option<&AdaptiveEngineProcessSettings>,
) -> PressureDecision {
    let either_pressure_unknown = settings.pressure_source == AdaptivePressureSource::Either
        && foreground_cpu_usage_percent.is_none()
        && total_cpu_usage_percent.is_none();
    let triggered = cpu_pressure_restraint_should_run(
        settings,
        foreground_cpu_usage_percent,
        total_cpu_usage_percent,
    );
    let can_hold = !triggered && can_hold_background_pressure(was_active, previous, settings);
    let held = can_hold
        && (either_pressure_unknown
            || cpu_pressure_above_recovery_threshold(
                settings,
                foreground_cpu_usage_percent,
                total_cpu_usage_percent,
            ));
    let active = triggered || held;

    #[cfg(feature = "runtime-benchmark")]
    let reason = {
        let missing_sample = match settings.pressure_source {
            AdaptivePressureSource::System => total_cpu_usage_percent.is_none(),
            AdaptivePressureSource::Foreground => foreground_cpu_usage_percent.is_none(),
            AdaptivePressureSource::Either => either_pressure_unknown,
            AdaptivePressureSource::Both => {
                total_cpu_usage_percent.is_none() || foreground_cpu_usage_percent.is_none()
            }
        };
        if triggered {
            "trigger_threshold"
        } else if held && either_pressure_unknown {
            "holding_during_missing_sample"
        } else if held {
            "recovery_band"
        } else if was_active && !can_hold {
            "pressure_settings_changed"
        } else if missing_sample {
            "missing_sample"
        } else if was_active {
            "below_recovery_threshold"
        } else {
            "below_trigger_threshold"
        }
    };
    PressureDecision {
        active,
        #[cfg(feature = "runtime-benchmark")]
        reason,
    }
}

pub(crate) fn can_hold_background_pressure(
    active: bool,
    previous: Option<&AdaptiveEngineProcessSettings>,
    settings: &AdaptiveEngineProcessSettings,
) -> bool {
    active && !previous.is_some_and(|previous| pressure_gate_changed(previous, settings))
}

pub(crate) struct AdaptiveActions {
    pub(crate) restraint: bool,
    pub(crate) placement: PlacementPolicies,
    pub(crate) independent_placement: bool,
}

pub(crate) fn adaptive_actions(
    settings: &AdaptiveEngineProcessSettings,
    restraint_idle_pause: Option<RestraintIdlePause>,
    background_pressure_triggered: bool,
    focus_and_launch_profile_target: bool,
    foreground_cpu_usage_percent: Option<f32>,
    total_cpu_usage_percent: Option<f32>,
    foreground_changed: bool,
) -> AdaptiveActions {
    let limit_during_restraint = settings.background_processor_limit_scoped();
    let background_limit_enabled = settings.background_processor_limit_enabled();
    let cpu_pressure_restraint_applies = settings.cpu_pressure_restraint_enabled
        && restraint_idle_pause.is_none()
        && background_pressure_triggered
        && (foreground_cpu_usage_percent.is_some() || total_cpu_usage_percent.is_some());
    let cpu_allocation_applies = background_limit_enabled
        && background_pressure_triggered
        && !focus_and_launch_profile_target
        && (!limit_during_restraint || cpu_pressure_restraint_applies);
    let zone_grace = focus_and_launch_profile_target;
    let dynamic_resource_zones_apply = settings.dynamic_resource_zones_enabled
        && !zone_grace
        && foreground_cpu_usage_percent.is_some()
        && !foreground_changed
        && cpu_pressure_restraint_should_run(
            settings,
            foreground_cpu_usage_percent,
            total_cpu_usage_percent,
        );
    let independent_placement_applies =
        (cpu_allocation_applies && !limit_during_restraint) || dynamic_resource_zones_apply;

    AdaptiveActions {
        restraint: cpu_pressure_restraint_applies,
        placement: PlacementPolicies {
            limit: cpu_allocation_applies,
            zones: dynamic_resource_zones_apply,
        },
        independent_placement: independent_placement_applies,
    }
}

impl DynamicResourceZoneSnapshot {
    pub(crate) fn prepare(
        &mut self,
        zones_apply: bool,
        background: &[CpuAllocationTarget],
        foreground: &[CpuAllocationTarget],
    ) -> bool {
        let attempted_zones = !background.is_empty() && !foreground.is_empty();
        if zones_apply
            && !background.is_empty()
            && foreground.is_empty()
            && self.status != ZoneStatus::Unavailable
        {
            self.status = ZoneStatus::Overridden;
            self.reason = "zone_foreground_unavailable";
        }
        if attempted_zones {
            self.status = ZoneStatus::Applying;
        }

        attempted_zones
    }
}

pub(crate) fn foreground_zone_processes<'a>(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PressureCatalog {
    Quiet,
    Foreground,
    Triggered,
    Held,
}

pub(crate) fn pressure_catalog(
    settings: &AdaptiveEngineProcessSettings,
    total_cpu_usage_percent: Option<f32>,
    was_active: bool,
    previous: Option<&AdaptiveEngineProcessSettings>,
) -> PressureCatalog {
    let system_pressure_started =
        cpu_pressure_restraint_should_run(settings, None, total_cpu_usage_percent);
    let system_pressure_held = !system_pressure_started
        && can_hold_background_pressure(was_active, previous, settings)
        && cpu_pressure_above_recovery_threshold(settings, None, total_cpu_usage_percent);
    // With only system pressure enabled, a quiet cycle cannot admit any new targets.
    // Leave shared observations untouched so Adaptive Processor Power can sample independently.
    let quiet_system_only = settings.pressure_source == AdaptivePressureSource::System
        && !settings.dynamic_resource_zones_enabled
        && !was_active
        && total_cpu_usage_percent.is_some_and(|usage| {
            (0.0..f32::from(settings.pressure_thresholds().0)).contains(&usage)
        });
    if quiet_system_only {
        PressureCatalog::Quiet
    } else if system_pressure_started {
        PressureCatalog::Triggered
    } else if system_pressure_held {
        PressureCatalog::Held
    } else {
        PressureCatalog::Foreground
    }
}

pub(crate) fn admits_candidate(
    process: &ProcessInfo,
    running_app: &crate::rules::RunningAppSelection,
    service_process_ids: Option<&BTreeSet<u32>>,
) -> bool {
    process.is_critical == Some(false)
        && process.can_set_information
        && !running_app.excludes(
            process.id,
            process.creation_time,
            process.image_path.as_deref(),
        )
        && !service_process_ids.is_some_and(|ids| {
            process.session_id.is_none_or(|id| id == 0)
                || process.is_service_account == Some(true)
                || ids.contains(&process.id)
        })
}

pub(crate) fn focus_protected(
    settings: &AdaptiveEngineProcessSettings,
    is_foreground: bool,
    restraint: bool,
) -> bool {
    !restraint
        || if is_foreground {
            settings.protect_focused_app
        } else {
            settings.protect_focused_children
        }
}

#[cfg(test)]
mod tests;
