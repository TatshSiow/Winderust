//! Resolve the processor limit and resource zones against a single topology observation.

use super::*;

#[derive(Clone, Copy)]
pub(crate) struct PlacementPolicies {
    pub(crate) limit: bool,
    pub(crate) zones: bool,
}

impl PlacementPolicies {
    fn needs_load(&self, settings: &AdaptiveEngineProcessSettings) -> bool {
        let fixed_selection = settings.cpu_allocation_method.uses_processor_selection();
        (self.limit && fixed_selection && settings.background_processor_selection.uses_percentage())
            || (self.zones
                && settings
                    .dynamic_resource_zone_settings
                    .background_processor_selection
                    .uses_percentage())
    }
}

pub(crate) struct PlacementSelections {
    pub(crate) limit: Option<CpuSelection>,
    pub(crate) zones: Option<(CpuSelection, CpuSelection)>,
    pub(crate) error: Option<String>,
}

#[derive(Default)]
pub(crate) struct PlacementHistory {
    cpu_allocation_selection: [Option<CpuAllocationSelection>; 2],
}

/// The projection is validated before the optional usage sample. Keep the topology and
/// settings borrowed until both selections have been resolved for this generation.
pub(crate) struct PlacementInputs<'a> {
    settings: &'a AdaptiveEngineProcessSettings,
    topology: Option<Result<&'a CpuTopology, &'a str>>,
    policies: PlacementPolicies,
    processors: Vec<LogicalProcessorInfo>,
    indexed_load_supported: bool,
    zone_domain_available: bool,
    limiter_error: Option<String>,
    zone_error: Option<String>,
    now: Instant,
}

impl PlacementInputs<'_> {
    pub(crate) fn should_sample_load(&self) -> bool {
        self.indexed_load_supported && self.policies.needs_load(self.settings)
    }
}

impl PlacementPolicies {
    pub(crate) fn prepare<'a>(
        self,
        settings: &'a AdaptiveEngineProcessSettings,
        topology: Option<Result<&'a CpuTopology, &'a str>>,
        now: Instant,
    ) -> PlacementInputs<'a> {
        let policies = self;
        let fixed_selection = settings.cpu_allocation_method.uses_processor_selection();

        let processors = topology
            .and_then(Result::ok)
            .map(cpu_allocation::logical_processors_for_group_zero)
            .unwrap_or_default();
        let zone_domain_available = topology.and_then(Result::ok).is_some_and(|topology| {
            topology.groups().len() == 1 && cpu_allocation::zone_domain_supported(1, &processors)
        });
        let limiter_error = topology
                .filter(|_| policies.limit)
                .and_then(|topology| {
                    if fixed_selection {
                        saved_processor_selection_error(
                            settings.background_processor_selection,
                            &settings.specific_processors,
                            topology,
                        )
                    } else {
                        topology.ok().and_then(|topology| {
                            (topology.groups().len() != 1 || processors.len() < 2).then(|| {
                                "Reduce affinity requires at least two logical processors in one active processor group (group 0).".to_owned()
                            })
                        })
                    }
                });
        let zone_error = topology.filter(|_| policies.zones).and_then(|topology| {
            saved_processor_selection_error(
                settings
                    .dynamic_resource_zone_settings
                    .background_processor_selection,
                &settings.dynamic_resource_zone_settings.specific_processors,
                topology,
            )
        });

        PlacementInputs {
            settings,
            topology,
            policies,
            processors,
            indexed_load_supported: topology
                .and_then(Result::ok)
                .is_some_and(CpuTopology::supports_indexed_loads),
            zone_domain_available,
            limiter_error,
            zone_error,
            now,
        }
    }
}

impl PlacementHistory {
    pub(crate) fn select(
        &mut self,
        inputs: PlacementInputs<'_>,
        usages: Option<&[f32]>,
        zones: &mut DynamicResourceZoneSnapshot,
    ) -> PlacementSelections {
        let PlacementInputs {
            settings,
            topology,
            policies,
            processors,
            indexed_load_supported,
            zone_domain_available,
            limiter_error,
            zone_error,
            now,
        } = inputs;
        // Never let a partial array or a changed layout reuse a previous load-based mask.
        let usages = if indexed_load_supported
            && usages.is_none_or(|loads| loads.len() == processors.len())
        {
            usages
        } else {
            self.cpu_allocation_selection = [None; 2];
            None
        };
        let fixed_selection = settings.cpu_allocation_method.uses_processor_selection();
        let cpu_allocation_mask = (policies.limit && limiter_error.is_none())
            .then(|| {
                if !fixed_selection {
                    return Some(cpu_allocation::logical_processor_mask(&processors));
                }
                self.cpu_allocation_mask(
                    settings.background_processor_selection,
                    &settings.specific_processors,
                    topology?.ok()?,
                    settings.processor_limit_percent,
                    if settings.background_processor_limit_scoped() {
                        CpuAllocationPolicy::ScopedRestraint
                    } else {
                        CpuAllocationPolicy::BackgroundLimit
                    },
                    &processors,
                    usages,
                    now,
                )
            })
            .flatten();
        let zone_masks = if policies.zones {
            if settings
                .dynamic_resource_zone_settings
                .validate(true)
                .is_err()
            {
                None
            } else if zone_domain_available && zone_error.is_none() {
                let config = &settings.dynamic_resource_zone_settings;
                let load_complete = !config.background_processor_selection.uses_percentage()
                    || usages.is_some_and(|loads| {
                        processors.iter().all(|processor| {
                            loads
                                .get(processor.index)
                                .is_some_and(|load| load.is_finite())
                        })
                    });
                let background = load_complete
                    .then(|| {
                        self.cpu_allocation_mask(
                            config.background_processor_selection,
                            &config.specific_processors,
                            topology?.ok()?,
                            dynamic_background_zone_percent(config.foreground_share_percent),
                            CpuAllocationPolicy::ResourceZones,
                            &processors,
                            usages,
                            now,
                        )
                    })
                    .flatten();
                background.and_then(|mask| {
                    dynamic_resource_zone_masks(
                        cpu_allocation::logical_processor_mask(&processors),
                        mask,
                    )
                })
            } else {
                None
            }
        } else {
            None
        };
        let cpu_allocation_selection = cpu_allocation_mask
            .and_then(|mask| CpuSelection::from_group_zero_mask(topology?.ok()?, mask).ok());
        let zone_selections = zone_masks.and_then(|(foreground, background)| {
            let topology = topology?.ok()?;
            Some((
                CpuSelection::from_group_zero_mask(topology, foreground).ok()?,
                CpuSelection::from_group_zero_mask(topology, background).ok()?,
            ))
        });
        if policies.zones && zone_masks.is_none() {
            zones.status = ZoneStatus::Unavailable;
            zones.reason = "zone_unavailable";
        }
        PlacementSelections {
            limit: cpu_allocation_selection,
            zones: zone_selections,
            error: limiter_error.or(zone_error),
        }
    }
}

impl DynamicResourceZoneSnapshot {
    pub(crate) fn record_allocation(
        &mut self,
        allocation: &cpu_allocation::CpuAllocationGeneration,
        attempted_zones: bool,
        zones_enabled: bool,
    ) {
        if let Some((foreground, background)) = allocation.zone_counts {
            self.status = ZoneStatus::Active;
            self.reason = "zone_active";
            self.foreground_targets = foreground;
            self.background_targets = background;
        } else {
            self.foreground_processors = 0;
            self.background_processors = 0;
            self.background_limit_targets = allocation.fallback_count;
            if attempted_zones {
                use crate::features::cpu_control::cpu_allocation::ZoneAllocationFailure;
                (self.status, self.reason) = match allocation.zone_failure {
                    ZoneAllocationFailure::Waiting => (ZoneStatus::Waiting, "zone_waiting"),
                    ZoneAllocationFailure::Overridden => {
                        (ZoneStatus::Overridden, "zone_foreground_unavailable")
                    }
                    ZoneAllocationFailure::Unavailable => {
                        (ZoneStatus::Unavailable, "zone_unavailable")
                    }
                    ZoneAllocationFailure::Degraded => (ZoneStatus::Degraded, "zone_retry"),
                };
            }
        }
        if allocation.snapshot.failed_processes > 0 && zones_enabled {
            self.status = ZoneStatus::Degraded;
            self.reason = "zone_retry";
        }
    }
}

#[derive(Clone, Copy)]
struct CpuAllocationSelection {
    mask: u64,
    kind: Option<LogicalProcessorKind>,
    percent: u8,
    domain: u64,
    selected_at: Instant,
}

#[derive(Clone, Copy)]
pub(crate) enum CpuAllocationPolicy {
    BackgroundLimit,
    ScopedRestraint,
    ResourceZones,
}

impl PlacementHistory {
    #[expect(
        clippy::too_many_arguments,
        reason = "both policies share one topology and load observation"
    )]
    fn cpu_allocation_mask(
        &mut self,
        selection: BackgroundProcessorSelection,
        specific_processors: &CpuSelection,
        topology: &CpuTopology,
        percent: u8,
        policy: CpuAllocationPolicy,
        processors: &[LogicalProcessorInfo],
        usages: Option<&[f32]>,
        now: Instant,
    ) -> Option<u64> {
        match selection {
            BackgroundProcessorSelection::LeastUsed => {
                return self.load_aware_cpu_allocation_mask(
                    percent, None, policy, processors, usages?, now,
                );
            }
            BackgroundProcessorSelection::LeastUsedPerformanceCores => {
                return self.load_aware_cpu_allocation_mask(
                    percent,
                    Some(LogicalProcessorKind::Performance),
                    policy,
                    processors,
                    usages?,
                    now,
                );
            }
            BackgroundProcessorSelection::LeastUsedEfficiencyCores => {
                return self.load_aware_cpu_allocation_mask(
                    percent,
                    Some(LogicalProcessorKind::Efficiency),
                    policy,
                    processors,
                    usages?,
                    now,
                );
            }
            _ => {}
        }

        self.cpu_allocation_selection
            [usize::from(matches!(policy, CpuAllocationPolicy::ResourceZones))] = None;
        selected_background_processor_mask(processors, selection, specific_processors, topology)
    }

    fn load_aware_cpu_allocation_mask(
        &mut self,
        percent: u8,
        kind: Option<LogicalProcessorKind>,
        policy: CpuAllocationPolicy,
        processors: &[LogicalProcessorInfo],
        usages: &[f32],
        now: Instant,
    ) -> Option<u64> {
        let slot = usize::from(matches!(policy, CpuAllocationPolicy::ResourceZones));
        let selection = &mut self.cpu_allocation_selection[slot];
        let domain = kind.map_or_else(
            || cpu_allocation::logical_processor_mask(processors),
            |kind| cpu_allocation::logical_processor_kind_mask(processors, kind),
        );
        let next_mask = load_aware_limited_core_mask(processors, usages, percent, kind)?;
        if next_mask == cpu_allocation::logical_processor_mask(processors) {
            *selection = None;
            return None;
        }

        let mask = if let Some(previous) = *selection {
            let same_pool = previous.kind == kind
                && previous.percent == percent
                && previous.domain == domain
                && previous.mask.count_ones() == next_mask.count_ones();
            let interval_elapsed =
                now.duration_since(previous.selected_at) >= CORE_REBALANCE_INTERVAL;
            let improves_load = || {
                average_masked_core_load(previous.mask, usages)
                    .zip(average_masked_core_load(next_mask, usages))
                    .is_some_and(|(previous_load, next_load)| {
                        previous_load - next_load >= CORE_REBALANCE_IMPROVEMENT_PERCENT
                    })
            };
            // A restrained worker can make any excluded CPU appear less busy.
            let can_rebalance = || match policy {
                CpuAllocationPolicy::ScopedRestraint => interval_elapsed && improves_load(),
                CpuAllocationPolicy::BackgroundLimit | CpuAllocationPolicy::ResourceZones => {
                    interval_elapsed || improves_load()
                }
            };
            if same_pool && !can_rebalance() {
                previous.mask
            } else {
                next_mask
            }
        } else {
            next_mask
        };

        if selection.is_none_or(|selection| {
            selection.mask != mask
                || selection.kind != kind
                || selection.percent != percent
                || selection.domain != domain
        }) {
            *selection = Some(CpuAllocationSelection {
                mask,
                kind,
                percent,
                domain,
                selected_at: now,
            });
        }
        Some(mask)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_rejects_unlabelled_loads_outside_one_dense_group() {
        use crate::cpu_topology::{test_multi_group_topology, test_topology, ProcessorGroup};

        let dense = test_topology();
        let multi = test_multi_group_topology();
        let sparse = CpuTopology::new(
            vec![
                dense.processors()[0].clone(),
                dense.processors()[63].clone(),
            ],
            vec![ProcessorGroup {
                number: 0,
                active_mask: 1 | (1 << 63),
            }],
            vec![],
            vec![],
        )
        .unwrap();
        let mut settings = AdaptiveEngineProcessSettings {
            cpu_allocation_method: CpuAllocationMethod::CpuSetsSoft,
            background_processor_selection: BackgroundProcessorSelection::LeastUsed,
            limit_background_processors_during_restraint: true,
            processor_limit_percent: 1,
            ..Default::default()
        };
        let policies = PlacementPolicies {
            limit: true,
            zones: true,
        };
        let now = Instant::now();
        let mut history = PlacementHistory::default();
        let mut select = |settings: &AdaptiveEngineProcessSettings,
                          layout: &CpuTopology,
                          loads: &[f32],
                          request| {
            let inputs = policies.prepare(settings, Some(Ok(layout)), now);
            assert_eq!(inputs.should_sample_load(), request);
            history.select(inputs, Some(loads), &mut Default::default())
        };
        let mut loads = [80.0; 64];
        loads[63] = 1.0;
        let initial = select(&settings, &dense, &loads, true);
        assert_eq!(
            initial.limit.unwrap().resolve_group_zero(&dense),
            Ok(1 << 63)
        );
        assert!(initial.zones.is_some());
        for (layout, readings, request) in [
            (&multi, &[1.0; 66][..], false),
            (&multi, &loads[..], false),
            (&sparse, &loads[..], false),
            (&dense, &loads[..63], true),
            (&dense, &[1.0; 65][..], true),
        ] {
            let blocked = select(&settings, layout, readings, request);
            assert!(blocked.limit.is_none() && blocked.zones.is_none());
        }
        // A recovered sample must not inherit the scoped restraint's previous hold.
        loads.swap(0, 63);
        let fresh = select(&settings, &dense, &loads, true);
        assert_eq!(fresh.limit.unwrap().resolve_group_zero(&dense), Ok(1));

        settings.background_processor_selection = BackgroundProcessorSelection::Custom;
        settings.specific_processors = CpuSelection::from_group_zero_mask(&multi, 2).unwrap();
        let fixed = select(&settings, &multi, &loads, false);
        assert_eq!(fixed.limit.unwrap().resolve_group_zero(&multi), Ok(2));
        assert!(fixed.zones.is_none());
    }

    #[test]
    fn sparse_load_requires_every_selected_processor_before_hysteresis() {
        use CpuAllocationPolicy::{BackgroundLimit, ResourceZones, ScopedRestraint};
        use LogicalProcessorKind::{Efficiency, Performance};

        let processors = [0, 63].map(|index| LogicalProcessorInfo {
            index,
            core_index: index,
            kind: if index == 0 { Performance } else { Efficiency },
            efficiency_class: u8::from(index == 0),
        });
        // Two readings do not establish the load of processor 63. A P-only
        // selection still has complete evidence for its own pool.
        let short = [5.0, 90.0];
        assert_eq!(
            load_aware_limited_core_mask(&processors, &short, 100, Some(Performance)),
            Some(1)
        );
        let mut loads = [f32::NAN; 64];
        loads[0] = 90.0;
        loads[63] = 5.0;
        let start = Instant::now();
        for policy in [BackgroundLimit, ScopedRestraint, ResourceZones] {
            let mut history = PlacementHistory::default();
            let mut select = |percent, values: &[f32], ms| {
                history.load_aware_cpu_allocation_mask(
                    percent,
                    None,
                    policy,
                    &processors,
                    values,
                    start + Duration::from_millis(ms),
                )
            };
            assert_eq!(select(100, &short, 0), None);
            assert_eq!(select(50, &loads, 0), Some(1 << 63));
            assert_eq!(select(50, &short, 1_000), None);
            let mut changed = loads;
            changed[0] = 5.0;
            changed[63] = f32::NAN;
            assert_eq!(select(50, &changed, 2_000), None);
            changed[63] = 90.0;
            let held = if matches!(policy, ScopedRestraint) {
                1 << 63
            } else {
                1
            };
            assert_eq!(select(50, &changed, 2_999), Some(held));
            assert_eq!(select(50, &changed, 3_000), Some(1));
        }
    }

    #[test]
    fn scoped_placement_waits_for_a_meaningful_load_improvement() {
        let processors: [_; 4] = std::array::from_fn(|index| LogicalProcessorInfo {
            index,
            core_index: index,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        });
        let mut manager = PlacementHistory::default();
        let start = Instant::now();
        let mut select = |percent, usages: [f32; 4], elapsed_ms| {
            manager.load_aware_cpu_allocation_mask(
                percent,
                None,
                CpuAllocationPolicy::ScopedRestraint,
                &processors,
                &usages,
                start + Duration::from_millis(elapsed_ms),
            )
        };
        let first_pair_is_cooler = [5.0, 5.0, 35.0, 35.0];
        let second_pair_is_cooler = [35.0, 35.0, 5.0, 5.0];

        assert_eq!(select(50, first_pair_is_cooler, 0), Some(0b0011));
        assert_eq!(select(50, second_pair_is_cooler, 2_999), Some(0b0011));
        assert_eq!(select(50, [10.0, 10.0, 5.0, 5.0], 3_000), Some(0b0011));
        assert_eq!(select(50, second_pair_is_cooler, 3_001), Some(0b1100));
        assert_eq!(select(50, first_pair_is_cooler, 3_002), Some(0b1100));
        assert_eq!(select(25, first_pair_is_cooler, 3_003), Some(0b0001));
    }
    #[test]
    fn placement_skips_unused_load_and_reports_missing_zone_topology() {
        let mut settings = AdaptiveEngineProcessSettings {
            cpu_allocation_method: CpuAllocationMethod::ReduceAffinity,
            background_processor_selection: BackgroundProcessorSelection::LeastUsed,
            ..Default::default()
        };
        let limit_only = PlacementPolicies {
            limit: true,
            zones: false,
        };
        assert!(!limit_only.needs_load(&settings));
        settings.cpu_allocation_method = CpuAllocationMethod::CpuSetsSoft;
        assert!(limit_only.needs_load(&settings));
        settings
            .dynamic_resource_zone_settings
            .background_processor_selection = BackgroundProcessorSelection::AllCoresNoSmt;
        let zones_only = PlacementPolicies {
            limit: false,
            zones: true,
        };
        assert!(!zones_only.needs_load(&settings));
        let mut status = DynamicResourceZoneSnapshot::default();
        let selections = PlacementHistory::default().select(
            zones_only.prepare(&settings, Some(Err("topology missing")), Instant::now()),
            None,
            &mut status,
        );
        assert!(selections.limit.is_none() && selections.zones.is_none());
        assert_eq!(selections.error.as_deref(), Some("topology missing"));
        assert_eq!(status.status, ZoneStatus::Unavailable);
    }
    #[test]
    fn zone_status_distinguishes_fallback_from_failed_restoration() {
        let mut generation = cpu_allocation::CpuAllocationGeneration {
            snapshot: Default::default(),
            zone_counts: None,
            fallback_count: 3,
            zone_failure: cpu_allocation::ZoneAllocationFailure::Overridden,
        };
        let mut zones = DynamicResourceZoneSnapshot {
            foreground_processors: 4,
            background_processors: 2,
            ..Default::default()
        };
        zones.record_allocation(&generation, true, true);
        assert_eq!(zones.status, ZoneStatus::Overridden);
        assert_eq!(zones.reason, "zone_foreground_unavailable");
        assert_eq!(zones.background_limit_targets, 3);
        assert_eq!(
            (zones.foreground_processors, zones.background_processors),
            (0, 0)
        );
        generation.snapshot.failed_processes = 1;
        zones.record_allocation(&generation, true, true);
        assert_eq!(zones.status, ZoneStatus::Degraded);
        assert_eq!(zones.reason, "zone_retry");
    }
}
