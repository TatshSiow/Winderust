//! Priority Control's automatic update entry points and per-feature policy state.
//! RuntimeCore retains the shared controllers, dispatch order and shutdown.
use super::{
    CycleObservations, DynamicPriorityBoostManager, DynamicPriorityBoostSnapshot,
    EfficiencyModeManager, EfficiencyModeSnapshot, GpuPriorityManager, GpuPrioritySnapshot,
    IoPriorityManager, IoPrioritySnapshot, MemoryPriorityManager, MemoryPrioritySnapshot,
    ProcessPriorityManager, ProcessPrioritySnapshot, RuntimeCore, Settings, ThreadPriorityManager,
    ThreadPrioritySnapshot,
};
use crate::runtime::automation::priority_compound::process_priority::{
    ProcessPriorityHandoff, ProcessPriorityPlan,
};
use crate::runtime::automation::PriorityPlan;
use std::time::Instant;

mod release;

#[derive(Default)]
pub(super) struct PriorityControl {
    efficiency_mode: EfficiencyModeManager,
    process_priority: ProcessPriorityManager,
    thread_priority: ThreadPriorityManager,
    pub(super) thread_verification_due: Option<Instant>,
    dynamic_priority_boost: DynamicPriorityBoostManager,
    pub(super) io_priority: IoPriorityManager,
    gpu_priority: GpuPriorityManager,
    memory_priority: MemoryPriorityManager,
}

impl RuntimeCore {
    pub(in crate::runtime::automation) fn priority_checks_pending_release(
        &self,
        now: Instant,
    ) -> bool {
        self.io_priority_controller
            .release_retry_delay(now)
            .is_some()
            || self
                .dynamic_priority_boost_controller
                .release_retry_delay(now)
                .is_some()
            || self
                .gpu_priority_controller
                .release_retry_delay(now)
                .is_some()
    }

    pub(in crate::runtime::automation) fn run_priority_and_efficiency_update(
        &mut self,
        settings: &Settings,
        priority: &PriorityPlan,
        observations: &mut CycleObservations,
    ) -> (EfficiencyModeSnapshot, ProcessPrioritySnapshot) {
        let guard = &settings.advanced.process_guard;
        let cross_session = settings.general.allow_cross_session_process_control;
        let efficiency_waiting = priority.efficiency_mode.waiting_for_source;
        let process_waiting = priority.process_priority.waiting_for_source;
        let foreground = if efficiency_waiting && process_waiting {
            None
        } else {
            observations.foreground_process_id()
        };
        let plan = if process_waiting {
            ProcessPriorityPlan::waiting_for_power_source()
        } else {
            ProcessPriorityManager::plan(
                &settings.process_priority,
                guard,
                settings.general.enabled,
                cross_session,
                foreground,
                observations,
            )
        }
        .scheduled(priority.process_priority.active);
        let mut results = Default::default();
        let handoff = Some(ProcessPriorityHandoff {
            manager: &self.priority_control.process_priority,
            plan: &plan,
            results: &mut results,
        });
        let efficiency = if efficiency_waiting {
            self.priority_control
                .efficiency_mode
                .pause_for_power_source(
                    &mut self.priority_efficiency_controller,
                    &mut self.action_log,
                    handoff,
                )
        } else {
            self.priority_control
                .efficiency_mode
                .update_with_process_priority(
                    &mut self.priority_efficiency_controller,
                    &settings.efficiency_mode,
                    guard,
                    settings.general.enabled,
                    cross_session,
                    foreground,
                    observations,
                    &mut self.action_log,
                    handoff,
                )
        };
        let mut process = self.priority_control.process_priority.apply_plan(
            &mut self.priority_efficiency_controller,
            plan,
            guard,
            cross_session,
            &mut self.action_log,
            &mut results,
        );
        let efficiency = self
            .priority_control
            .efficiency_mode
            .finish_deferred_releases(
                &self.priority_efficiency_controller,
                efficiency,
                results.release,
                &mut self.action_log,
            );
        process.waiting_for_power_source = process_waiting;
        (efficiency, process)
    }

    pub(in crate::runtime::automation) fn run_efficiency_mode_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> EfficiencyModeSnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .efficiency_mode
                .pause_for_power_source(
                    &mut self.priority_efficiency_controller,
                    &mut self.action_log,
                    None,
                );
        }
        let foreground_process_id = observations.foreground_process_id();
        self.priority_control.efficiency_mode.update(
            &mut self.priority_efficiency_controller,
            &settings.efficiency_mode,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            foreground_process_id,
            observations,
            &mut self.action_log,
        )
    }

    pub(in crate::runtime::automation) fn run_process_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> ProcessPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .process_priority
                .pause_for_power_source(
                    &mut self.priority_efficiency_controller,
                    &mut self.action_log,
                );
        }
        self.priority_control.process_priority.update(
            &mut self.priority_efficiency_controller,
            &settings.process_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(in crate::runtime::automation) fn run_thread_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
        now: Instant,
        focus_only: bool,
    ) -> (ThreadPrioritySnapshot, Option<Instant>) {
        let previous = self.priority_control.thread_verification_due.take();
        if waiting_for_power_source {
            let status = self
                .priority_control
                .thread_priority
                .pause_for_power_source(&mut self.thread_priority_controller, &mut self.action_log);
            return (status, None);
        }
        // Repeated foreground events must never push back verification of new threads or drift.
        let verify_by = previous.filter(|deadline| {
            focus_only
                && now < *deadline
                && self
                    .thread_priority_controller
                    .release_retry_delay(now)
                    .is_none()
        });
        let status = self.priority_control.thread_priority.update(
            &mut self.thread_priority_controller,
            &settings.thread_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
            verify_by.is_some(),
        );
        if status.enabled && !status.observation_paused {
            self.priority_control.thread_verification_due =
                Some(verify_by.unwrap_or(now + super::super::PRIORITY_CONTROL_REFRESH_INTERVAL));
        }
        (status, verify_by)
    }

    pub(in crate::runtime::automation) fn run_dynamic_priority_boost_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> DynamicPriorityBoostSnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .dynamic_priority_boost
                .pause_for_power_source(
                    &mut self.dynamic_priority_boost_controller,
                    &mut self.action_log,
                );
        }
        self.priority_control.dynamic_priority_boost.update(
            &mut self.dynamic_priority_boost_controller,
            &settings.dynamic_priority_boost,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(in crate::runtime::automation) fn run_io_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> IoPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .io_priority
                .pause_for_power_source(&mut self.io_priority_controller, &mut self.action_log);
        }
        self.priority_control.io_priority.update(
            &mut self.io_priority_controller,
            &settings.io_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(in crate::runtime::automation) fn run_gpu_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> GpuPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .gpu_priority
                .pause_for_power_source(&mut self.gpu_priority_controller, &mut self.action_log);
        }
        self.priority_control.gpu_priority.update(
            &mut self.gpu_priority_controller,
            &settings.gpu_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(in crate::runtime::automation) fn run_memory_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> MemoryPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .memory_priority
                .pause_for_power_source(
                    &mut self.memory_priority_controller,
                    &mut self.action_log,
                );
        }
        self.priority_control.memory_priority.update_rules(
            &mut self.memory_priority_controller,
            &settings.memory_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }
}
