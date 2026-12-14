//! Priority Control shares the worker's observations and clock. Adaptive Engine
//! reads the combined Efficiency Mode and Process Priority state between stages.
use super::*;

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
        if schedule.is_due(scheduler, RefreshDomain::IoPriority, now) {
            let io_priority_status = runner.run_io_priority_update(
                self.settings,
                priority.io_priority.waiting_for_source,
                observations,
            );
            update_io_priority_status(self.shared, io_priority_status);
            schedule.schedule_next(scheduler, RefreshDomain::IoPriority, now);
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
        if schedule.is_due(scheduler, RefreshDomain::DynamicPriorityBoost, now) {
            let dynamic_priority_boost_status = runner.run_dynamic_priority_boost_update(
                self.settings,
                priority.dynamic_priority_boost.waiting_for_source,
                observations,
            );
            update_dynamic_priority_boost_status(self.shared, dynamic_priority_boost_status);
            schedule.schedule_next(scheduler, RefreshDomain::DynamicPriorityBoost, now);
        }
        if schedule.is_due(scheduler, RefreshDomain::GpuPriority, now) {
            let gpu_priority_status = runner.run_gpu_priority_update(
                self.settings,
                priority.gpu_priority.waiting_for_source,
                observations,
            );
            update_gpu_priority_status(self.shared, gpu_priority_status);
            schedule.schedule_next(scheduler, RefreshDomain::GpuPriority, now);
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
