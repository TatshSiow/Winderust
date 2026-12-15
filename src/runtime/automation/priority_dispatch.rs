//! Priority Control shares the worker's observations and clock. Adaptive Engine
//! reads the combined Efficiency Mode and Process Priority state between stages.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PriorityChecks {
    pub(super) reuse_until: Instant,
    verify_by: Option<Instant>,
}

pub(super) struct PriorityDispatch<'a> {
    pub(super) settings: &'a Settings,
    pub(super) shared: &'a SharedAutomationState,
    pub(super) plan: &'a RefreshPlan,
    pub(super) now: Instant,
    pub(super) focus_only: bool,
}

impl PriorityDispatch<'_> {
    pub(super) fn before_adaptive(
        &self,
        runner: &mut RuntimeCore,
        scheduler: &mut RefreshScheduler,
        observations: &mut CycleObservations,
    ) {
        let schedule = &self.plan.schedule;
        let priority = &self.plan.priority;
        let now = self.now;
        let efficiency_due = schedule.is_due(scheduler, RefreshDomain::EfficiencyMode, now);
        let process_due = schedule.is_due(scheduler, RefreshDomain::ProcessPriority, now);
        if efficiency_due
            && process_due
            && priority.efficiency_mode.active
            && priority.process_priority.active
        {
            let (efficiency, process) =
                runner.run_priority_and_efficiency_update(self.settings, observations);
            update_efficiency_mode_status(self.shared, efficiency);
            update_process_priority_status(self.shared, process);
            schedule.schedule_next(scheduler, RefreshDomain::EfficiencyMode, now);
            schedule.schedule_next(scheduler, RefreshDomain::ProcessPriority, now);
            return;
        }
        if efficiency_due {
            let efficiency_mode_status = runner.run_efficiency_mode_update(
                self.settings,
                priority.efficiency_mode.waiting_for_source,
                observations,
            );
            update_efficiency_mode_status(self.shared, efficiency_mode_status);
            schedule.schedule_next(scheduler, RefreshDomain::EfficiencyMode, now);
        }
        if process_due {
            let process_priority_status = runner.run_process_priority_update(
                self.settings,
                priority.process_priority.waiting_for_source,
                observations,
            );
            update_process_priority_status(self.shared, process_priority_status);
            schedule.schedule_next(scheduler, RefreshDomain::ProcessPriority, now);
        }
    }

    pub(super) fn after_adaptive(
        &self,
        runner: &mut RuntimeCore,
        scheduler: &mut RefreshScheduler,
        observations: &mut CycleObservations,
    ) {
        let schedule = &self.plan.schedule;
        let priority = &self.plan.priority;
        let now = self.now;
        let io_due = schedule.is_due(scheduler, RefreshDomain::IoPriority, now);
        let boost_due = schedule.is_due(scheduler, RefreshDomain::DynamicPriorityBoost, now);
        let gpu_due = schedule.is_due(scheduler, RefreshDomain::GpuPriority, now);
        let domains = [
            (
                RefreshDomain::IoPriority,
                priority.io_priority.active,
                io_due,
            ),
            (
                RefreshDomain::DynamicPriorityBoost,
                priority.dynamic_priority_boost.active,
                boost_due,
            ),
            (
                RefreshDomain::GpuPriority,
                priority.gpu_priority.active,
                gpu_due,
            ),
        ];
        let checked_at = Instant::now().max(now);
        let mut complete = domains.iter().any(|&(_, active, _)| active)
            && domains.iter().all(|&(_, active, due)| !active || due)
            && !runner.priority_checks_pending_release(checked_at);
        let reusable = runner.priority_checks.filter(|checks| {
            complete
                && self.focus_only
                && checked_at < checks.reuse_until
                && observations.priority_observations_known()
        });
        // An earlier policy can pause or queue a release during this pass.
        let can_continue = |runner: &RuntimeCore, complete: bool| {
            complete
                && reusable.is_some_and(|checks| {
                    let current = Instant::now();
                    current < checks.reuse_until && !runner.priority_checks_pending_release(current)
                })
        };
        observations.set_reuse_priority_checks(reusable.is_some());
        if io_due {
            let io_priority_status = runner.run_io_priority_update(
                self.settings,
                priority.io_priority.waiting_for_source,
                observations,
            );
            complete &= !priority.io_priority.active
                || (io_priority_status.enabled && !io_priority_status.observation_paused);
            update_io_priority_status(self.shared, io_priority_status);
        }
        if schedule.is_due(scheduler, RefreshDomain::ThreadPriority, now) {
            let (thread_priority_status, verify_by) = runner.run_thread_priority_update(
                self.settings,
                priority.thread_priority.waiting_for_source,
                observations,
                Instant::now(),
                self.focus_only && priority.thread_priority.active,
            );
            update_thread_priority_status(self.shared, thread_priority_status);
            if let Some(deadline) = verify_by {
                scheduler.schedule_now(RefreshDomain::ThreadPriority, deadline);
            } else {
                schedule.schedule_next(scheduler, RefreshDomain::ThreadPriority, now);
            }
        }
        if boost_due {
            observations.set_reuse_priority_checks(can_continue(runner, complete));
            let dynamic_priority_boost_status = runner.run_dynamic_priority_boost_update(
                self.settings,
                priority.dynamic_priority_boost.waiting_for_source,
                observations,
            );
            complete &= !priority.dynamic_priority_boost.active
                || (dynamic_priority_boost_status.enabled
                    && !dynamic_priority_boost_status.observation_paused);
            update_dynamic_priority_boost_status(self.shared, dynamic_priority_boost_status);
        }
        if gpu_due {
            observations.set_reuse_priority_checks(can_continue(runner, complete));
            let gpu_priority_status = runner.run_gpu_priority_update(
                self.settings,
                priority.gpu_priority.waiting_for_source,
                observations,
            );
            complete &= !priority.gpu_priority.active
                || (gpu_priority_status.enabled && !gpu_priority_status.observation_paused);
            update_gpu_priority_status(self.shared, gpu_priority_status);
        }
        observations.set_reuse_priority_checks(false);
        // Expire reuse from the last full check, but allow the next switch to
        // verify the first skipped check before waking the worker separately.
        let next = checked_at + PRIORITY_CONTROL_REFRESH_INTERVAL;
        let checks = match reusable {
            Some(mut checks) if observations.priority_check_reused() => {
                checks.verify_by.get_or_insert(next);
                checks
            }
            _ => PriorityChecks {
                reuse_until: next,
                verify_by: None,
            },
        };
        if io_due || boost_due || gpu_due {
            complete &= observations.priority_observations_known()
                && !runner.priority_checks_pending_release(checked_at);
            runner.priority_checks = complete.then_some(checks);
        }
        // A later failure must not cancel verification of previously skipped targets.
        for (domain, active, due) in domains {
            if !due {
                continue;
            }
            if let Some(deadline) = checks.verify_by.filter(|_| active) {
                scheduler.schedule_now(domain, deadline);
            } else {
                schedule.schedule_next(scheduler, domain, now);
            }
        }
        if schedule.is_due(scheduler, RefreshDomain::MemoryPriority, now) {
            let memory_priority_status = runner.run_memory_priority_update(
                self.settings,
                priority.memory_priority.waiting_for_source,
                observations,
            );
            update_memory_priority_status(self.shared, memory_priority_status);
            schedule.schedule_next(scheduler, RefreshDomain::MemoryPriority, now);
        }
    }
}
