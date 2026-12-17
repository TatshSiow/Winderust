//! Build a polling schedule from one settings snapshot. Dispatch keeps its
//! explicit feature order. Only live ownership can extend a one-shot wake.
use super::*;

#[cfg(test)]
mod tests;

pub(super) struct PassInputs<'a> {
    pub(super) configured: &'a Settings,
    pub(super) settings: &'a Settings,
    pub(super) plugged_in: Option<bool>,
    pub(super) watcher_active: bool,
    pub(super) hidden: bool,
    pub(super) settings_changed: bool,
    pub(super) newly_blocked: bool,
    pub(super) instance_balancing_reset: bool,
    pub(super) controller_poll_required: bool,
    pub(super) wake: &'a WakeSchedule,
}

pub(super) struct RefreshPlan {
    pub(super) schedule: RefreshSchedule,
    pub(super) adaptive_uses_running_app: bool,
    pub(super) source: SourcePolicy,
    pub(super) priority: PriorityPlan,
    pub(super) power_plan_checks_required: bool,
    pub(super) adaptive_waits_for_source: bool,
    pub(super) cpu_limiter_refresh_requested: bool,
    pub(super) cpu_limiter_release_pending: bool,
    timer_resolution_active: bool,
    sampling: WatcherSampling,
}

/// By Running App owns acquisition retries. Controller repairs keep their own deadlines.
#[derive(Default)]
pub(super) struct RunningAppRefresh {
    retry_seconds: u64,
    regular_check: Option<Instant>,
    paused: bool,
}

impl RunningAppRefresh {
    pub(super) fn context_changed(&mut self) {
        self.retry_seconds = 0;
    }

    pub(super) fn session_failed(&mut self, already_paused: bool) {
        self.paused |= already_paused;
    }

    pub(super) fn adaptive_due(
        &mut self,
        plan: &RefreshPlan,
        scheduler: &mut RefreshScheduler,
        now: Instant,
        refresh_due: bool,
        selection: &crate::rules::RunningAppSelection,
    ) -> bool {
        use RefreshDomain::AdaptiveEngineProcess;
        let due = plan.schedule.is_due(scheduler, AdaptiveEngineProcess, now);
        if !plan.adaptive_uses_running_app {
            *self = Self::default();
            return due;
        }
        if refresh_due {
            return false;
        }
        if selection.is_unknown() {
            // Enter the existing pause path once, even if focus events keep arriving.
            scheduler.wait_for_event(AdaptiveEngineProcess);
            return !std::mem::replace(&mut self.paused, true);
        }
        due
    }

    pub(super) fn refreshed(
        &mut self,
        plan: &RefreshPlan,
        scheduler: &mut RefreshScheduler,
        now: Instant,
        selection: &crate::rules::RunningAppSelection,
    ) {
        use RefreshDomain::{AdaptiveEngineProcess, ByRunningApp};
        let mut delay = plan.schedule.interval(ByRunningApp);
        if plan.adaptive_uses_running_app {
            // A healthy deferred pass already has a due deadline. Wake a parked
            // consumer once on recovery, or once to release on the first failure.
            if selection.is_unknown() != self.paused {
                scheduler.schedule_now(AdaptiveEngineProcess, now);
            } else if self.paused {
                scheduler.wait_for_event(AdaptiveEngineProcess);
            }
            if !selection.is_unknown() {
                self.paused = false;
            }
            self.retry_seconds = if selection.needs_retry() {
                (2 * self.retry_seconds).clamp(1, 15)
            } else {
                0
            };
            if self.retry_seconds != 0 {
                if let Some(earlier) = self.regular_check.filter(|t| *t > now) {
                    delay = delay.min(earlier - now);
                }
            }
            self.regular_check = Some(now + delay);
            if self.retry_seconds != 0 {
                delay = delay.min(Duration::from_secs(self.retry_seconds));
            }
        }
        scheduler.schedule_after(ByRunningApp, now, delay);
    }
}

struct WatcherSampling {
    keep_running: bool,
    instance_limits: bool,
    instance_balancing: bool,
}

impl WatcherSampling {
    fn configure(
        input: &PassInputs<'_>,
        runner: &RuntimeCore,
        schedule: &mut RefreshSchedule,
    ) -> Self {
        use RefreshDomain::*;
        let keep_running = keep_running_required(input.configured);
        let instance_limits = instance_limits_required(input.configured);
        let sampling = Self {
            keep_running: input.watcher_active && keep_running,
            instance_limits: input.watcher_active && instance_limits,
            instance_balancing: input.watcher_active
                && instance_balancing_required(input.configured),
        };
        let context_changed = input.wake.instance_context_changed;
        schedule.set(
            KeepRunning,
            input.settings_changed
                || input.wake.keep_running_requested
                || sampling.keep_running
                || (keep_running && context_changed)
                || runner.keep_running.has_pending(),
            KEEP_RUNNING_REFRESH_INTERVAL,
        );
        schedule.set(
            InstanceLimits,
            input.settings_changed
                || sampling.instance_limits
                || (instance_limits && context_changed),
            INSTANCE_LIMITS_REFRESH_INTERVAL,
        );
        schedule.set(
            InstanceBalancing,
            input.settings_changed
                || input.instance_balancing_reset
                || context_changed
                || sampling.instance_balancing
                || runner.instance_balancing.active(),
            INSTANCE_BALANCING_REFRESH_INTERVAL,
        );
        sampling
    }
}

impl PassInputs<'_> {
    fn interval(&self, interval: Duration) -> Duration {
        automation_refresh_interval(self.hidden, self.settings.adaptive_engine.enabled, interval)
    }

    fn configure_process_discovery(
        &self,
        schedule: &mut RefreshSchedule,
        source: &SourcePolicy,
        priority: &PriorityPlan,
        memory_trim_active: bool,
        fast_discovery: &mut bool,
    ) {
        use RefreshDomain::*;
        if self.settings_changed || self.newly_blocked {
            *fast_discovery = [
                (EfficiencyMode, priority.efficiency_mode.active),
                (CpuSetsSoft, source.cpu_sets_soft_active),
                (ProcessorAffinityHard, source.processor_affinity_hard_active),
                (ProcessPriority, priority.process_priority.active),
                (ThreadPriority, priority.thread_priority.active),
                (DynamicPriorityBoost, priority.dynamic_priority_boost.active),
                (IoPriority, priority.io_priority.active),
                (GpuPriority, priority.gpu_priority.active),
                (MemoryPriority, priority.memory_priority.active),
            ]
            .into_iter()
            .any(|(domain, active)| active && has_actionable_process_rule(self.settings, domain));
        }
        schedule.set(
            ProcessAppearance,
            process_appearance_scan_required_for_runtime(
                self.settings,
                source.cpu_limiter_active,
                memory_trim_active,
                source.cpu_sets_soft_active || source.processor_affinity_hard_active,
                priority.any_active(),
                source.adaptive_engine_process_active,
            ),
            process_appearance_refresh_interval(
                self.hidden,
                self.settings.adaptive_engine.enabled,
                source.cpu_limiter_active || *fast_discovery,
            ),
        );
    }

    fn configure_priority(&self, schedule: &mut RefreshSchedule, priority: &PriorityPlan) {
        use RefreshDomain::*;
        let interval = self.interval(PRIORITY_CONTROL_REFRESH_INTERVAL);
        for (domain, policy) in [
            (EfficiencyMode, &priority.efficiency_mode),
            (ProcessPriority, &priority.process_priority),
            (ThreadPriority, &priority.thread_priority),
            (DynamicPriorityBoost, &priority.dynamic_priority_boost),
            (IoPriority, &priority.io_priority),
            (GpuPriority, &priority.gpu_priority),
            (MemoryPriority, &priority.memory_priority),
        ] {
            schedule.set(domain, policy.refresh_required, interval);
        }
    }
}

impl RefreshPlan {
    pub(super) fn running_app_due(
        &self,
        scheduler: &RefreshScheduler,
        now: Instant,
        generation_lost: Option<bool>,
    ) -> bool {
        generation_lost == Some(true)
            || self
                .schedule
                .is_due(scheduler, RefreshDomain::ByRunningApp, now)
    }

    pub(super) fn new(
        input: PassInputs<'_>,
        runner: &RuntimeCore,
        fast_discovery: &mut bool,
    ) -> Self {
        use RefreshDomain::*;
        let settings = input.settings;
        let configured = input.configured;
        let changed = input.settings_changed;
        let source =
            SourcePolicy::new(configured, settings, input.plugged_in, input.watcher_active);
        let priority = PriorityPlan::new(
            configured,
            settings,
            input.plugged_in,
            input.watcher_active,
            changed,
            runner.recovery_blocked(),
        );
        let mut schedule = RefreshSchedule::default();
        input.configure_priority(&mut schedule, &priority);
        let memory_trim_active =
            feature_refresh_required(configured, configured.memory_trim.enabled);
        input.configure_process_discovery(
            &mut schedule,
            &source,
            &priority,
            memory_trim_active,
            fast_discovery,
        );

        let allocation_interval = input.interval(CPU_ALLOCATION_REFRESH_INTERVAL);
        schedule.set(
            CpuSetsSoft,
            changed || source.cpu_sets_soft_active,
            allocation_interval,
        );
        schedule.set(
            ProcessorAffinityHard,
            changed || source.processor_affinity_hard_active,
            allocation_interval,
        );
        let cpu_limiter_refresh_requested = changed || source.cpu_limiter_active;
        let cpu_limiter_release_pending = runner.cpu_limiter_release_pending();
        schedule.set(
            CpuLimiter,
            cpu_limiter_refresh_requested
                || cpu_limiter_release_pending
                || source.cpu_limiter_waits_for_source,
            CPU_LIMITER_REFRESH_INTERVAL,
        );
        schedule.set(
            AdaptiveEngineProcess,
            changed
                || source.adaptive_engine_process_active
                || source.adaptive_engine_process_waits_for_source,
            if source.adaptive_engine_process_waits_for_source {
                POWER_SOURCE_RECHECK_INTERVAL
            } else {
                adaptive_engine_process_refresh_interval(settings)
            },
        );
        schedule.set(
            BottleneckClassifier,
            !input.hidden && bottleneck_classifier_required(settings),
            BOTTLENECK_CLASSIFIER_REFRESH_INTERVAL,
        );

        // The ordinary power plan check returns a variable delay after dispatch.
        let power_plan_checks_required = source.power_plan_waits_for_source
            || power_plan_checks_required(settings)
            || runner.has_temporary_power_plan();
        let running_app = feature_refresh_required(settings, by_running_app_required(settings));
        schedule.set(
            ByRunningApp,
            changed || running_app || runner.has_temporary_power_plan(),
            input.interval(PERFORMANCE_MODE_REFRESH_INTERVAL),
        );
        let adaptive_waits_for_source = runner.adaptive_power_plan_waiting_for_source();
        schedule.set(
            AdaptivePowerPlan,
            adaptive_waits_for_source
                || changed
                || feature_refresh_required(settings, adaptive_power_plan_required(settings))
                || runner.adaptive_power_plan_managed(),
            if adaptive_waits_for_source {
                configured_check_interval(settings)
            } else {
                ADAPTIVE_POWER_PLAN_REFRESH_INTERVAL
            },
        );
        schedule.set(
            ControllerActivity,
            input.controller_poll_required,
            CONTROLLER_ACTIVITY_POLL_INTERVAL,
        );

        let sampling = WatcherSampling::configure(&input, runner, &mut schedule);
        let suspension_active = runner.app_suspension_active();
        schedule.set(
            AppSuspension,
            changed
                || app_suspension_required(configured)
                || input.wake.app_suspension_requested
                || suspension_active,
            input.interval(APP_SUSPENSION_REFRESH_INTERVAL),
        );
        schedule.set(
            AppSuspensionForegroundRelease,
            suspension_active,
            input.interval(APP_SUSPENSION_FOREGROUND_RELEASE_INTERVAL),
        );
        schedule.set(
            MemoryTrim,
            changed || input.wake.memory_trim_requested || memory_trim_active,
            input.interval(MEMORY_TRIM_REFRESH_INTERVAL),
        );
        schedule.set(
            ResourceThresholds,
            changed
                || feature_refresh_required(configured, resource_thresholds_required(configured)),
            Duration::from_secs(1),
        );
        schedule.set(
            SleepPrevention,
            changed || feature_refresh_required(configured, sleep_prevention_required(configured)),
            SLEEP_PREVENTION_REFRESH_INTERVAL,
        );
        let timer_resolution_active = (!source.timer_resolution_waits_for_source
            && feature_refresh_required(settings, timer_resolution_required(settings)))
            || runner.timer_resolution_request_active();
        schedule.set(
            TimerResolution,
            changed || timer_resolution_active,
            input.interval(TIMER_RESOLUTION_REFRESH_INTERVAL),
        );

        Self {
            schedule,
            adaptive_uses_running_app: running_app && source.adaptive_engine_process_active,
            source,
            priority,
            power_plan_checks_required,
            adaptive_waits_for_source,
            cpu_limiter_refresh_requested,
            cpu_limiter_release_pending,
            timer_resolution_active,
            sampling,
        }
    }

    pub(super) fn apply_foreground(
        &self,
        scheduler: &mut RefreshScheduler,
        now: Instant,
        settings: &Settings,
        runner: &RuntimeCore,
    ) {
        if self.power_plan_checks_required && runner.power_plan_needs_foreground(settings) {
            scheduler.schedule_now(RefreshDomain::PowerPlanCheck, now);
        }
        for domain in priority_foreground_domains(settings) {
            if self.schedule.required(domain) {
                scheduler.schedule_now(domain, now);
            }
        }
        if memory_trim_needs_foreground(settings) {
            scheduler.schedule_now(RefreshDomain::MemoryTrim, now);
        }
        // Leave periodic deadlines intact when all three tiers have the same effect.
        if self.source.cpu_sets_soft_active && cpu_sets_soft_needs_foreground(settings) {
            scheduler.schedule_now(RefreshDomain::CpuSetsSoft, now);
        }
        if self.source.processor_affinity_hard_active
            && processor_affinity_hard_needs_foreground(settings)
        {
            scheduler.schedule_now(RefreshDomain::ProcessorAffinityHard, now);
        }
        if self.cpu_limiter_release_pending
            || (self.source.cpu_limiter_active
                && crate::features::cpu_control::cpu_limiter::requires_foreground_observation(
                    &settings.cpu_limiter,
                ))
        {
            scheduler.schedule_now(RefreshDomain::CpuLimiter, now);
        }
    }

    pub(super) fn schedule_timer_resolution(
        &self,
        scheduler: &mut RefreshScheduler,
        now: Instant,
        status: &TimerResolutionSnapshot,
    ) {
        if self.source.windows_event_watcher_active
            && !status.observation_paused
            && status.last_error.is_none()
        {
            scheduler.wait_for_event(RefreshDomain::TimerResolution);
        } else {
            self.schedule
                .schedule_next(scheduler, RefreshDomain::TimerResolution, now);
        }
    }

    pub(super) fn source_recheck_required(&self, configured: &Settings) -> bool {
        self.source.recheck_required(
            configured,
            &self.priority,
            self.timer_resolution_active,
            self.power_plan_checks_required,
        )
    }

    pub(super) fn next_wait(
        &mut self,
        scheduler: &RefreshScheduler,
        runner: &RuntimeCore,
        now: Instant,
        power_plan_wait: Option<Duration>,
        retry_interval: Duration,
        has_sleep_watcher: bool,
    ) -> Option<Duration> {
        use RefreshDomain::*;
        // One-shot settings and command wakes have been consumed. A launch,
        // suspended member or release retry can have changed during this pass.
        self.schedule.set_required(
            KeepRunning,
            self.sampling.keep_running || runner.keep_running.has_pending(),
        );
        self.schedule
            .set_required(InstanceLimits, self.sampling.instance_limits);
        self.schedule.set_required(
            InstanceBalancing,
            self.sampling.instance_balancing || runner.instance_balancing.active(),
        );
        self.schedule.set_required(
            AppSuspensionForegroundRelease,
            runner.app_suspension_active(),
        );
        self.schedule.set(
            CpuAllocationReconciliation,
            runner.cpu_allocation_release_retry_pending(),
            retry_interval,
        );
        if runner.cpu_allocation_immediate_reconciliation_pending() {
            return Some(Duration::ZERO);
        }
        let wait = self.schedule.minimum_wait(scheduler, power_plan_wait, now);
        // A retiring watcher still owns a thread that the worker must join.
        let sleep_delay = runner
            .sleep_prevention_manager
            .temporary_wait(now)
            .or_else(|| has_sleep_watcher.then_some(TEMPORARY_SLEEP_WATCHER_RETIREMENT_INTERVAL));
        sleep_delay.map_or(wait, |delay| Some(min_worker_wait(wait, delay)))
    }
}
