//! Classify one snapshot without draining commands. Keep Running wakes with
//! the event batch. Manual suspension and trim wake at the later dispatch time.
use super::{
    AutomationWakeEvents, ProcessControlCommand, RefreshDomain, RefreshScheduler, SchedulerEvent,
};
use std::{collections::VecDeque, time::Instant};

pub(super) struct WakeSchedule {
    pub(super) memory_trim_requested: bool,
    pub(super) app_suspension_requested: bool,
    pub(super) keep_running_requested: bool,
    pub(super) instance_context_changed: bool,
}

impl WakeSchedule {
    pub(super) fn new(
        events: &AutomationWakeEvents,
        commands: &VecDeque<ProcessControlCommand>,
    ) -> Self {
        let mut wake = Self {
            memory_trim_requested: false,
            app_suspension_requested: false,
            keep_running_requested: false,
            instance_context_changed: events.suspend_resume
                || events.session_changed
                || events.windows_event_watcher_change.is_some(),
        };
        for command in commands {
            wake.memory_trim_requested |= command.is_memory_trim();
            wake.app_suspension_requested |= command.is_app_suspension();
            wake.keep_running_requested |=
                matches!(command, ProcessControlCommand::KeepRunningResume { .. });
            if wake.memory_trim_requested
                && wake.app_suspension_requested
                && wake.keep_running_requested
            {
                break;
            }
        }
        wake
    }

    pub(super) fn apply_events(
        &self,
        scheduler: &mut RefreshScheduler,
        now: Instant,
        events: &AutomationWakeEvents,
        settings_changed: bool,
        instance_balancing_reset: bool,
    ) {
        if settings_changed {
            // All domains are due at the same instant, including any queued resume.
            scheduler.invalidate(SchedulerEvent::SettingsChanged, now);
            return;
        }
        if events.windows_event_watcher_change.is_some() {
            scheduler.schedule_now(RefreshDomain::PowerPlanCheck, now);
            scheduler.schedule_now(RefreshDomain::SleepPrevention, now);
            scheduler.schedule_now(RefreshDomain::TimerResolution, now);
        }
        if events.foreground_changed {
            scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);
        }
        if events.window_created {
            scheduler.invalidate(SchedulerEvent::WindowCreated, now);
        }
        if events.power_changed {
            scheduler.invalidate(SchedulerEvent::PowerChanged, now);
        }
        if events.clock_changed {
            scheduler.invalidate(SchedulerEvent::ClockChanged, now);
        }
        if events.session_changed {
            scheduler.invalidate(SchedulerEvent::SessionChanged, now);
        }
        if self.instance_context_changed {
            scheduler.schedule_now(RefreshDomain::InstanceLimits, now);
        }
        if instance_balancing_reset || self.instance_context_changed {
            scheduler.schedule_now(RefreshDomain::InstanceBalancing, now);
        }
        if self.keep_running_requested || self.instance_context_changed {
            scheduler.schedule_now(RefreshDomain::KeepRunning, now);
        }
    }

    pub(super) fn apply_commands(&self, scheduler: &mut RefreshScheduler, now: Instant) {
        if self.app_suspension_requested {
            scheduler.invalidate(SchedulerEvent::AppSuspensionRequested, now);
        }
        if self.memory_trim_requested {
            scheduler.invalidate(SchedulerEvent::MemoryTrimRequested, now);
        }
    }
}

#[cfg(test)]
mod tests;
