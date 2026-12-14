//! Resolve the processor limit and resource zones against a single topology observation.

use super::*;

pub(super) struct PlacementPolicies {
    pub(super) limit: bool,
    pub(super) zones: bool,
}

impl PlacementPolicies {
    pub(super) fn needs_load(&self, settings: &AdaptiveEngineProcessSettings) -> bool {
        let fixed_selection = settings.cpu_allocation_method.uses_processor_selection();
        (self.limit && fixed_selection && settings.background_processor_selection.uses_percentage())
            || (self.zones
                && settings
                    .dynamic_resource_zone_settings
                    .background_processor_selection
                    .uses_percentage())
    }
}

pub(super) struct PlacementSelections {
    pub(super) limit: Option<CpuSelection>,
    pub(super) zones: Option<(CpuSelection, CpuSelection)>,
    pub(super) error: Option<String>,
}

impl AdaptiveEngineProcessManager {
    pub(super) fn placement_selections(
        &mut self,
        settings: &AdaptiveEngineProcessSettings,
        topology: Option<Result<&CpuTopology, &str>>,
        policies: PlacementPolicies,
        needs_load: bool,
        zones: &mut DynamicResourceZoneSnapshot,
    ) -> PlacementSelections {
        let fixed_selection = settings.cpu_allocation_method.uses_processor_selection();
        let now = Instant::now();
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
        let usages = needs_load
            .then(|| self.per_processor_usage.sample())
            .flatten();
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
                    usages.as_deref(),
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
                    || usages.as_ref().is_some_and(|loads| {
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
                            usages.as_deref(),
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
    pub(super) fn record_allocation(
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
                use crate::cpu_allocation::ZoneAllocationFailure;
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
