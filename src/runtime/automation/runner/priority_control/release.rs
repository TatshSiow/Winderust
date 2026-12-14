//! Retry previously requested releases without repeating policy selection.
//! The recovery helper and shared Process Priority controller must be checked first.
use std::time::{Duration, Instant};

use super::super::{
    record_adaptive_io_releases, record_adaptive_power_releases,
    update_dynamic_priority_boost_status, update_efficiency_mode_status, update_feature_status,
    update_gpu_priority_status, update_io_priority_status, update_process_priority_status,
    update_thread_priority_status, EfficiencyModeManager, MemoryPriorityManager, RuntimeCore,
    RuntimeFeatureStatus, SharedAutomationState,
};
use crate::{action_log::ActionLogFeature, control::memory_priority::MemoryPriorityReleaseOwner};

impl RuntimeCore {
    pub(in crate::runtime::automation::runner) fn retry_priority_releases(
        &mut self,
        shared: &SharedAutomationState,
        now: Instant,
    ) -> Option<String> {
        fn current_feature_status<T: Clone>(
            shared: &SharedAutomationState,
            select: impl FnOnce(&RuntimeFeatureStatus) -> &T,
        ) -> T {
            select(&shared.lock_state().status.feature_status).clone()
        }

        let process_failure = |property, process_name, process_id, error| {
            format!("{property} restoration failed for {process_name} ({process_id}): {error}")
        };
        let retries = if let Some(next) = self.blocked_recovery_recheck.as_mut() {
            if now < *next
                || !self
                    .priority_efficiency_controller
                    .has_pending_priority_release()
            {
                return None;
            }
            *next = now + Duration::from_secs(1);
            if !crate::crash_recovery::recovery_helper_has_exited() {
                return None;
            }
            self.priority_efficiency_controller
                .retry_priority_after_helper_exit(now)
        } else {
            self.priority_efficiency_controller
                .retry_pending_releases(now)
        };
        if retries.process_priority_restored.is_some()
            || self
                .priority_control
                .process_priority
                .reported_release_is_resolved(&self.priority_efficiency_controller)
        {
            let status = current_feature_status(shared, |features| &features.process_priority);
            update_process_priority_status(
                shared,
                self.priority_control.process_priority.report_release_retry(
                    &self.priority_efficiency_controller,
                    retries.process_priority_restored.unwrap_or_default(),
                    status,
                    &mut self.action_log,
                ),
            );
        }
        let refresh_efficiency_mode = retries.efficiency_mode.is_some()
            || self
                .priority_control
                .efficiency_mode
                .reported_release_is_resolved(&self.priority_efficiency_controller);
        if let Some(summary) = retries.efficiency_mode {
            EfficiencyModeManager::record_release_summary(
                summary,
                &mut self.action_log,
                "efficiency_mode.release_reason_retry_completed",
            );
        }
        if refresh_efficiency_mode {
            let status = current_feature_status(shared, |features| &features.efficiency_mode);
            update_efficiency_mode_status(
                shared,
                self.priority_control
                    .efficiency_mode
                    .with_release_status(&self.priority_efficiency_controller, status),
            );
        }
        if let Some(summary) = retries.adaptive_restraint_power {
            record_adaptive_power_releases(&mut self.action_log, summary);
        }
        let mut errors = retries
            .other
            .failures
            .into_iter()
            .map(|failure| {
                process_failure(
                    failure.property,
                    failure.process_name,
                    failure.process_id,
                    failure.error,
                )
            })
            .collect::<Vec<_>>();
        if self.recovery_blocked() {
            return (!errors.is_empty()).then(|| errors.join("; "));
        }
        if self.thread_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let summary = self.thread_priority_controller.retry_pending_releases(now);
            let status = current_feature_status(shared, |features| &features.thread_priority);
            update_thread_priority_status(
                shared,
                self.priority_control.thread_priority.report_release_retry(
                    &self.thread_priority_controller,
                    summary,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        if self.io_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let retries = self.io_priority_controller.retry_pending_releases(now);
            record_adaptive_io_releases(&mut self.action_log, retries.adaptive_engine);
            errors.extend(retries.process_list.failures.into_iter().map(|failure| {
                process_failure(
                    "I/O Priority",
                    failure.process_name,
                    failure.process_id,
                    failure.error,
                )
            }));
            let status = current_feature_status(shared, |features| &features.io_priority);
            update_io_priority_status(
                shared,
                self.priority_control.io_priority.report_release_retry(
                    &self.io_priority_controller,
                    retries.static_policy,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        if self.gpu_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let summary = self.gpu_priority_controller.retry_pending_releases(now);
            let status = current_feature_status(shared, |features| &features.gpu_priority);
            update_gpu_priority_status(
                shared,
                self.priority_control.gpu_priority.report_release_retry(
                    &self.gpu_priority_controller,
                    summary,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        let memory_retry_due =
            self.memory_priority_controller.release_retry_delay(now) == Some(Duration::ZERO);
        let memory_retries = self.memory_priority_controller.retry_pending_releases(now);
        for (owner, count) in memory_retries.restored_by_owner {
            let feature = match owner {
                MemoryPriorityReleaseOwner::MemoryPriority => ActionLogFeature::MemoryPriority,
                MemoryPriorityReleaseOwner::AdaptiveEngine => ActionLogFeature::AdaptiveEngine,
            };
            MemoryPriorityManager::record_restoration(
                &mut self.action_log,
                feature,
                count,
                "restoration retry completed",
            );
        }
        errors.extend(
            memory_retries
                .failures
                .into_iter()
                .filter(|failure| {
                    failure.pending_owner != Some(MemoryPriorityReleaseOwner::MemoryPriority)
                })
                .map(|failure| {
                    process_failure(
                        "Memory Priority",
                        failure.process_name,
                        failure.process_id,
                        failure.error,
                    )
                }),
        );
        if memory_retry_due {
            let status = current_feature_status(shared, |features| &features.memory_priority);
            update_feature_status(
                shared,
                self.priority_control
                    .memory_priority
                    .with_static_release_status(&self.memory_priority_controller, status),
                |features| &features.memory_priority,
                |features| &mut features.memory_priority,
            );
        }
        if self
            .dynamic_priority_boost_controller
            .release_retry_delay(now)
            == Some(Duration::ZERO)
        {
            let summary = self
                .dynamic_priority_boost_controller
                .retry_pending_releases(now);
            let status =
                current_feature_status(shared, |features| &features.dynamic_priority_boost);
            update_dynamic_priority_boost_status(
                shared,
                self.priority_control
                    .dynamic_priority_boost
                    .report_release_retry(
                        &self.dynamic_priority_boost_controller,
                        summary,
                        status,
                        &mut self.action_log,
                    ),
            );
        }
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}
