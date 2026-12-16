//! Power-source decisions shared by automation dispatch and its fallback wake.

use super::{
    priority_plan::PriorityPlan,
    requirements::{
        adaptive_enablement_varies_by_source, adaptive_engine_process_required,
        adaptive_engine_process_waits_for_source, cpu_allocation_source_difference,
        cpu_limiter_policy_varies_by_source, cpu_limiter_required, cpu_sets_soft_required,
        feature_refresh_required, processor_affinity_hard_required,
        timer_resolution_enablement_varies_by_source, timer_resolution_policy_varies_by_source,
        CpuAllocationSourceDifference,
    },
    Settings,
};
use crate::rules::power_plan_inputs::{
    ordinary_power_plan_policy_varies_by_source, ordinary_power_plan_waits_for_source,
};

pub(super) struct SourcePolicy {
    source_known: bool,
    pub(super) windows_event_watcher_active: bool,
    cpu_limiter_policy_varies: bool,
    pub(super) cpu_limiter_active: bool,
    pub(super) cpu_limiter_waits_for_source: bool,
    pub(super) cpu_allocation_wait: Option<CpuAllocationSourceDifference>,
    pub(super) cpu_sets_soft_active: bool,
    pub(super) processor_affinity_hard_active: bool,
    pub(super) adaptive_engine_process_waits_for_source: bool,
    pub(super) adaptive_engine_process_active: bool,
    pub(super) power_plan_waits_for_source: bool,
    pub(super) timer_resolution_waits_for_source: bool,
}

impl SourcePolicy {
    pub(super) fn new(
        configured: &Settings,
        settings: &Settings,
        plugged_in: Option<bool>,
        windows_event_watcher_active: bool,
    ) -> Self {
        let source_known = plugged_in.is_some();
        let cpu_limiter_policy_varies = (!source_known || !windows_event_watcher_active)
            && cpu_limiter_policy_varies_by_source(configured);
        let cpu_limiter_waits_for_source = !source_known && cpu_limiter_policy_varies;
        let cpu_allocation_wait = (!source_known)
            .then(|| cpu_allocation_source_difference(configured))
            .flatten();
        let explicit_cpu_allocation_allowed =
            settings.general.enabled && cpu_allocation_wait.is_none();
        let adaptive_engine_process_waits_for_source =
            adaptive_engine_process_waits_for_source(configured, plugged_in);

        Self {
            source_known,
            windows_event_watcher_active,
            cpu_limiter_policy_varies,
            cpu_limiter_active: !cpu_limiter_waits_for_source
                && feature_refresh_required(settings, cpu_limiter_required(settings)),
            cpu_limiter_waits_for_source,
            cpu_allocation_wait,
            cpu_sets_soft_active: explicit_cpu_allocation_allowed
                && cpu_sets_soft_required(settings),
            processor_affinity_hard_active: explicit_cpu_allocation_allowed
                && processor_affinity_hard_required(settings),
            adaptive_engine_process_waits_for_source,
            adaptive_engine_process_active: !adaptive_engine_process_waits_for_source
                && feature_refresh_required(settings, adaptive_engine_process_required(settings)),
            power_plan_waits_for_source: ordinary_power_plan_waits_for_source(
                configured, plugged_in,
            ),
            timer_resolution_waits_for_source: !source_known
                && timer_resolution_policy_varies_by_source(configured),
        }
    }

    pub(super) fn recheck_required(
        &self,
        configured: &Settings,
        priority: &PriorityPlan,
        timer_resolution_active: bool,
        power_plan_checks_required: bool,
    ) -> bool {
        // A scheduled feature pass can observe a new source. Idle features may
        // need a fallback when they cannot receive power-source notifications.
        self.cpu_allocation_wait.is_some()
            || (!self.windows_event_watcher_active
                && self.source_known
                && !self.cpu_sets_soft_active
                && !self.processor_affinity_hard_active
                && cpu_allocation_source_difference(configured).is_some())
            || priority.source_recheck()
            || self.timer_resolution_waits_for_source
            || (!timer_resolution_active
                && !self.windows_event_watcher_active
                && timer_resolution_enablement_varies_by_source(configured))
            || (!self.windows_event_watcher_active
                && (adaptive_enablement_varies_by_source(configured)
                    || self.cpu_limiter_policy_varies
                    || (!power_plan_checks_required
                        && ordinary_power_plan_policy_varies_by_source(configured))))
    }
}

#[cfg(test)]
mod tests;
