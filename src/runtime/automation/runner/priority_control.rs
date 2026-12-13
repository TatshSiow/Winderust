//! Priority Control's automatic update entry points and per-feature policy state.
//! RuntimeCore retains the shared controllers, dispatch order and shutdown.
use super::{
    CycleObservations, DynamicPriorityBoostManager, DynamicPriorityBoostSnapshot,
    EfficiencyModeManager, EfficiencyModeSnapshot, GpuPriorityManager, GpuPrioritySnapshot,
    IoPriorityManager, IoPrioritySnapshot, MemoryPriorityManager, MemoryPrioritySnapshot,
    ProcessPriorityManager, ProcessPrioritySnapshot, RuntimeCore, Settings, ThreadPriorityManager,
    ThreadPrioritySnapshot,
};

mod release;

#[derive(Default)]
pub(super) struct PriorityControl {
    efficiency_mode: EfficiencyModeManager,
    process_priority: ProcessPriorityManager,
    thread_priority: ThreadPriorityManager,
    dynamic_priority_boost: DynamicPriorityBoostManager,
    io_priority: IoPriorityManager,
    gpu_priority: GpuPriorityManager,
    memory_priority: MemoryPriorityManager,
}

impl RuntimeCore {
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
    ) -> ThreadPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .priority_control
                .thread_priority
                .pause_for_power_source(
                    &mut self.thread_priority_controller,
                    &mut self.action_log,
                );
        }
        self.priority_control.thread_priority.update(
            &mut self.thread_priority_controller,
            &settings.thread_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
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
