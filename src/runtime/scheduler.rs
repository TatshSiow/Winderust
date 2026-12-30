use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum RefreshDomain {
    PowerPlanCheck,
    EfficiencyMode,
    AppSuspension,
    AppSuspensionForegroundRelease,
    CpuSetsSoft,
    ProcessorAffinityHard,
    CpuLimiter,
    CpuAllocationReconciliation,
    ByRunningApp,
    AdaptiveEngineProcess,
    BottleneckClassifier,
    AdaptivePowerPlan,
    ProcessPriority,
    ThreadPriority,
    DynamicPriorityBoost,
    IoPriority,
    GpuPriority,
    MemoryPriority,
    MemoryTrim,
    ResourceThresholds,
    TimerResolution,
    SleepPrevention,
    KeepRunning,
    InstanceLimits,
    InstanceBalancing,
    ProcessAppearance,
    ControllerActivity,
}

pub(crate) const ALL_REFRESH_DOMAINS: [RefreshDomain; 27] = [
    RefreshDomain::PowerPlanCheck,
    RefreshDomain::EfficiencyMode,
    RefreshDomain::AppSuspension,
    RefreshDomain::AppSuspensionForegroundRelease,
    RefreshDomain::CpuSetsSoft,
    RefreshDomain::ProcessorAffinityHard,
    RefreshDomain::CpuLimiter,
    RefreshDomain::CpuAllocationReconciliation,
    RefreshDomain::ByRunningApp,
    RefreshDomain::AdaptiveEngineProcess,
    RefreshDomain::BottleneckClassifier,
    RefreshDomain::AdaptivePowerPlan,
    RefreshDomain::ProcessPriority,
    RefreshDomain::ThreadPriority,
    RefreshDomain::DynamicPriorityBoost,
    RefreshDomain::IoPriority,
    RefreshDomain::GpuPriority,
    RefreshDomain::MemoryPriority,
    RefreshDomain::MemoryTrim,
    RefreshDomain::ResourceThresholds,
    RefreshDomain::TimerResolution,
    RefreshDomain::SleepPrevention,
    RefreshDomain::KeepRunning,
    RefreshDomain::InstanceLimits,
    RefreshDomain::InstanceBalancing,
    RefreshDomain::ProcessAppearance,
    RefreshDomain::ControllerActivity,
];

// RefreshPlan adds the power plan and process policies that depend on focus.
const FOREGROUND_DOMAINS: [RefreshDomain; 4] = [
    RefreshDomain::AppSuspensionForegroundRelease,
    RefreshDomain::AdaptiveEngineProcess,
    RefreshDomain::AdaptivePowerPlan,
    RefreshDomain::TimerResolution,
];

const WINDOW_CREATED_DOMAINS: [RefreshDomain; 3] = [
    RefreshDomain::ProcessAppearance,
    RefreshDomain::AppSuspension,
    RefreshDomain::SleepPrevention,
];

const APP_SWITCH_DOMAINS: [RefreshDomain; 2] = [
    RefreshDomain::AppSuspensionForegroundRelease,
    RefreshDomain::TimerResolution,
];

const PROCESS_POLICY_DOMAINS: [RefreshDomain; 11] = [
    RefreshDomain::EfficiencyMode,
    RefreshDomain::CpuSetsSoft,
    RefreshDomain::ProcessorAffinityHard,
    RefreshDomain::CpuLimiter,
    RefreshDomain::ProcessPriority,
    RefreshDomain::ThreadPriority,
    RefreshDomain::DynamicPriorityBoost,
    RefreshDomain::IoPriority,
    RefreshDomain::GpuPriority,
    RefreshDomain::MemoryPriority,
    RefreshDomain::MemoryTrim,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchedulerEvent {
    SettingsChanged,
    ForegroundChanged,
    WindowCreated,
    PowerChanged,
    SessionChanged,
    ClockChanged,
    InputActivity,
    AppSwitch,
    AppSwitchMouseClick,
    ProcessAppeared,
    AppSuspensionRequested,
    MemoryTrimRequested,
    ControllerActivity,
}

/// Owns the outer runtime worker deadlines. Feature-local sampling history and cooldowns remain
/// with their existing managers.
pub(crate) struct RefreshScheduler {
    deadlines: [Instant; ALL_REFRESH_DOMAINS.len()],
    waiting_for_event: u32,
    #[cfg(test)]
    due_checks: std::cell::Cell<u32>,
}

/// One pass's polling requirements. Only the scheduler retains deadlines
/// across passes. A domain may run once and then stop polling before sleep.
#[derive(Default)]
pub(crate) struct RefreshSchedule {
    enabled: u32,
    intervals: [Duration; ALL_REFRESH_DOMAINS.len()],
}

const _: () = assert!(ALL_REFRESH_DOMAINS.len() <= u32::BITS as usize);

impl RefreshSchedule {
    pub(crate) fn set(&mut self, domain: RefreshDomain, required: bool, interval: Duration) {
        self.intervals[domain as usize] = interval;
        self.set_required(domain, required);
    }

    pub(crate) fn set_required(&mut self, domain: RefreshDomain, required: bool) {
        let bit = 1 << (domain as usize);
        if required {
            self.enabled |= bit;
        } else {
            self.enabled &= !bit;
        }
    }

    pub(crate) fn required(&self, domain: RefreshDomain) -> bool {
        self.enabled & (1 << (domain as usize)) != 0
    }

    pub(crate) fn is_due(
        &self,
        scheduler: &RefreshScheduler,
        domain: RefreshDomain,
        now: Instant,
    ) -> bool {
        self.required(domain) && scheduler.is_due(domain, now)
    }

    pub(crate) fn interval(&self, domain: RefreshDomain) -> Duration {
        self.intervals[domain as usize]
    }

    pub(crate) fn schedule_next(
        &self,
        scheduler: &mut RefreshScheduler,
        domain: RefreshDomain,
        now: Instant,
    ) {
        scheduler.schedule_after(domain, now, self.interval(domain));
    }

    pub(crate) fn minimum_wait(
        &self,
        scheduler: &RefreshScheduler,
        current: Option<Duration>,
        now: Instant,
    ) -> Option<Duration> {
        let mut pending = self.enabled & !scheduler.waiting_for_event;
        if pending == 0 {
            return current;
        }
        // The earliest deadline and the shortest interval cap can belong to
        // different features. Subtract the common clock only once.
        let first = pending.trailing_zeros() as usize;
        let mut deadline = scheduler.deadlines[first];
        let mut cap = self.intervals[first];
        pending &= pending - 1;
        while pending != 0 {
            let index = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            deadline = deadline.min(scheduler.deadlines[index]);
            cap = cap.min(self.intervals[index]);
        }
        let wait = deadline.saturating_duration_since(now).min(cap);
        Some(current.map_or(wait, |existing| existing.min(wait)))
    }
}

impl RefreshScheduler {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            deadlines: [now; ALL_REFRESH_DOMAINS.len()],
            waiting_for_event: 0,
            #[cfg(test)]
            due_checks: std::cell::Cell::new(0),
        }
    }

    pub(crate) fn is_due(&self, domain: RefreshDomain, now: Instant) -> bool {
        let due = self
            .deadline(domain)
            .is_some_and(|deadline| now >= deadline);
        #[cfg(test)]
        if due {
            self.due_checks
                .set(self.due_checks.get() | (1 << domain as usize));
        }
        due
    }

    /// Count each positive deadline check once per pass, even if several callers ask.
    #[cfg(test)]
    pub(crate) fn take_due_checks(&self) -> u32 {
        self.due_checks.take()
    }

    pub(crate) fn wait_for_event(&mut self, domain: RefreshDomain) {
        self.waiting_for_event |= 1 << (domain as usize);
    }

    pub(crate) fn schedule_now(&mut self, domain: RefreshDomain, now: Instant) {
        self.waiting_for_event &= !(1 << (domain as usize));
        self.deadlines[domain as usize] = now;
    }

    pub(crate) fn schedule_after(
        &mut self,
        domain: RefreshDomain,
        now: Instant,
        interval: Duration,
    ) {
        self.schedule_now(domain, now + interval);
    }

    pub(crate) fn invalidate(&mut self, event: SchedulerEvent, now: Instant) {
        match event {
            SchedulerEvent::SettingsChanged => {
                self.schedule_domains_now(&ALL_REFRESH_DOMAINS, now);
            }
            SchedulerEvent::ForegroundChanged => {
                self.schedule_domains_now(&FOREGROUND_DOMAINS, now);
            }
            SchedulerEvent::WindowCreated => {
                self.schedule_domains_now(&WINDOW_CREATED_DOMAINS, now);
            }
            SchedulerEvent::PowerChanged => {
                self.schedule_now(RefreshDomain::PowerPlanCheck, now);
                self.schedule_now(RefreshDomain::TimerResolution, now);
            }
            SchedulerEvent::InputActivity | SchedulerEvent::ClockChanged => {
                self.schedule_now(RefreshDomain::PowerPlanCheck, now);
            }
            SchedulerEvent::SessionChanged => {
                self.schedule_now(RefreshDomain::PowerPlanCheck, now);
                self.schedule_now(RefreshDomain::ByRunningApp, now);
                self.schedule_domains_now(&FOREGROUND_DOMAINS, now);
                self.schedule_domains_now(&WINDOW_CREATED_DOMAINS, now);
                self.schedule_domains_now(&PROCESS_POLICY_DOMAINS, now);
                self.schedule_now(RefreshDomain::InstanceLimits, now);
                self.schedule_now(RefreshDomain::InstanceBalancing, now);
            }
            SchedulerEvent::AppSwitch | SchedulerEvent::AppSwitchMouseClick => {
                self.schedule_domains_now(&APP_SWITCH_DOMAINS, now);
            }
            SchedulerEvent::ProcessAppeared => {
                self.schedule_domains_now(&PROCESS_POLICY_DOMAINS, now);
                self.schedule_now(RefreshDomain::ByRunningApp, now);
                self.schedule_now(RefreshDomain::SleepPrevention, now);
                self.schedule_now(RefreshDomain::AdaptiveEngineProcess, now);
            }
            SchedulerEvent::AppSuspensionRequested => {
                self.schedule_now(RefreshDomain::AppSuspension, now);
            }
            SchedulerEvent::MemoryTrimRequested => {
                self.schedule_now(RefreshDomain::MemoryTrim, now);
            }
            SchedulerEvent::ControllerActivity => {
                self.schedule_now(RefreshDomain::PowerPlanCheck, now);
            }
        }
    }

    pub(crate) fn remaining(&self, domain: RefreshDomain, now: Instant) -> Duration {
        self.deadline(domain).map_or(Duration::MAX, |deadline| {
            deadline.saturating_duration_since(now)
        })
    }

    fn deadline(&self, domain: RefreshDomain) -> Option<Instant> {
        (self.waiting_for_event & (1 << (domain as usize)) == 0)
            .then_some(self.deadlines[domain as usize])
    }

    fn schedule_domains_now(&mut self, domains: &[RefreshDomain], now: Instant) {
        for domain in domains {
            self.schedule_now(*domain, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    fn future_scheduler(now: Instant) -> RefreshScheduler {
        let mut scheduler = RefreshScheduler::new(now);
        for domain in ALL_REFRESH_DOMAINS {
            scheduler.schedule_after(domain, now, HOUR);
        }
        scheduler
    }

    fn assert_only_due(scheduler: &RefreshScheduler, now: Instant, expected: &[RefreshDomain]) {
        for domain in ALL_REFRESH_DOMAINS {
            assert_eq!(
                scheduler.is_due(domain, now),
                expected.contains(&domain),
                "unexpected due state for {domain:?}"
            );
        }
    }

    #[test]
    fn settings_invalidates_every_domain() {
        let now = Instant::now();
        let mut scheduler = future_scheduler(now);

        scheduler.invalidate(SchedulerEvent::SettingsChanged, now);

        assert_only_due(&scheduler, now, &ALL_REFRESH_DOMAINS);
    }

    #[test]
    fn foreground_invalidates_only_foreground_sensitive_domains() {
        let now = Instant::now();
        let mut scheduler = future_scheduler(now);

        scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);

        assert_only_due(&scheduler, now, &FOREGROUND_DOMAINS);
    }

    #[test]
    fn window_creation_invalidates_process_appearance_and_app_suspension() {
        let now = Instant::now();
        let mut scheduler = future_scheduler(now);

        scheduler.invalidate(SchedulerEvent::WindowCreated, now);

        assert_only_due(&scheduler, now, &WINDOW_CREATED_DOMAINS);
    }

    #[test]
    fn session_change_combines_foreground_window_and_power_invalidations() {
        let now = Instant::now();
        let mut scheduler = future_scheduler(now);
        let expected = ALL_REFRESH_DOMAINS
            .into_iter()
            .filter(|domain| {
                FOREGROUND_DOMAINS.contains(domain)
                    || WINDOW_CREATED_DOMAINS.contains(domain)
                    || PROCESS_POLICY_DOMAINS.contains(domain)
                    || *domain == RefreshDomain::PowerPlanCheck
                    || *domain == RefreshDomain::ByRunningApp
                    || *domain == RefreshDomain::InstanceLimits
                    || *domain == RefreshDomain::InstanceBalancing
            })
            .collect::<Vec<_>>();

        scheduler.invalidate(SchedulerEvent::SessionChanged, now);

        assert_only_due(&scheduler, now, &expected);
    }

    #[test]
    fn input_clock_and_controller_activity_only_force_a_power_plan_check() {
        let now = Instant::now();
        for event in [
            SchedulerEvent::ClockChanged,
            SchedulerEvent::InputActivity,
            SchedulerEvent::ControllerActivity,
        ] {
            let mut scheduler = future_scheduler(now);
            scheduler.invalidate(event, now);
            assert_only_due(&scheduler, now, &[RefreshDomain::PowerPlanCheck]);
        }
    }

    #[test]
    fn both_app_switch_inputs_share_the_same_deadline_mapping() {
        let now = Instant::now();
        for event in [
            SchedulerEvent::AppSwitch,
            SchedulerEvent::AppSwitchMouseClick,
        ] {
            let mut scheduler = future_scheduler(now);
            scheduler.invalidate(event, now);
            assert_only_due(&scheduler, now, &APP_SWITCH_DOMAINS);
        }
    }

    #[test]
    fn process_appearance_invalidates_only_process_consumers() {
        let now = Instant::now();
        let mut scheduler = future_scheduler(now);

        scheduler.invalidate(SchedulerEvent::ProcessAppeared, now);

        let mut expected = PROCESS_POLICY_DOMAINS.to_vec();
        expected.extend([
            RefreshDomain::ByRunningApp,
            RefreshDomain::SleepPrevention,
            RefreshDomain::AdaptiveEngineProcess,
        ]);
        assert_only_due(&scheduler, now, &expected);
    }

    #[test]
    fn manual_requests_force_only_the_requested_domain() {
        let now = Instant::now();
        let mut suspension = future_scheduler(now);
        suspension.invalidate(SchedulerEvent::AppSuspensionRequested, now);
        assert_only_due(&suspension, now, &[RefreshDomain::AppSuspension]);

        let mut trim = future_scheduler(now);
        trim.invalidate(SchedulerEvent::MemoryTrimRequested, now);
        assert_only_due(&trim, now, &[RefreshDomain::MemoryTrim]);
    }

    #[test]
    fn minimum_wait_uses_only_required_domains_and_preserves_dormancy() {
        let now = Instant::now();
        let mut scheduler = RefreshScheduler::new(now);
        scheduler.schedule_after(RefreshDomain::EfficiencyMode, now, Duration::from_secs(9));
        scheduler.schedule_after(RefreshDomain::MemoryTrim, now, Duration::from_secs(5));

        let mut plan = RefreshSchedule::default();
        assert_eq!(plan.minimum_wait(&scheduler, None, now), None);
        plan.set(RefreshDomain::EfficiencyMode, true, Duration::from_secs(3));
        plan.set(RefreshDomain::MemoryTrim, false, Duration::from_secs(1));
        assert_eq!(
            plan.minimum_wait(&scheduler, None, now),
            Some(Duration::from_secs(3))
        );
        plan.set(RefreshDomain::MemoryTrim, true, Duration::from_secs(10));
        assert_eq!(
            plan.minimum_wait(&scheduler, Some(Duration::from_secs(2)), now),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn every_domain_can_wake_alone_and_be_withdrawn_without_losing_its_deadline() {
        let now = Instant::now();
        let mut scheduler = RefreshScheduler::new(now);
        let mut plan = RefreshSchedule::default();
        for (index, domain) in ALL_REFRESH_DOMAINS.into_iter().enumerate() {
            assert_eq!(domain as usize, index);
            let interval = Duration::from_millis(index as u64 + 1);
            plan.set(domain, true, interval);
            assert!(plan.is_due(&scheduler, domain, now));
            plan.schedule_next(&mut scheduler, domain, now);
            assert!(!plan.is_due(&scheduler, domain, now));
            assert_eq!(plan.minimum_wait(&scheduler, None, now), Some(interval));
            plan.set_required(domain, false);
            assert_eq!(plan.minimum_wait(&scheduler, None, now), None);
            assert!(!plan.is_due(&scheduler, domain, now + interval));
            assert_eq!(scheduler.remaining(domain, now), interval);
            plan.set_required(domain, true);
            assert_eq!(
                plan.minimum_wait(&scheduler, None, now + interval),
                Some(Duration::ZERO)
            );
            plan.set_required(domain, false);
        }
    }

    #[test]
    fn mixed_deadlines_and_caps_match_per_domain_waits() {
        let start = Instant::now();
        let mut scheduler = RefreshScheduler::new(start);
        for (index, domain) in ALL_REFRESH_DOMAINS.into_iter().enumerate() {
            scheduler.schedule_after(
                domain,
                start,
                Duration::from_millis(100 + index as u64 * 17),
            );
        }
        for stride in [1, 2, 3, 5, 17, 27] {
            let mut plan = RefreshSchedule::default();
            for (index, domain) in ALL_REFRESH_DOMAINS.into_iter().enumerate() {
                plan.set(
                    domain,
                    index % stride == 0,
                    Duration::from_millis(270 - index as u64 * 10),
                );
            }
            for elapsed in [0, 50, 100, 300] {
                let now = start + Duration::from_millis(elapsed);
                for external in [None, Some(Duration::from_millis(25)), Some(Duration::ZERO)] {
                    let expected = ALL_REFRESH_DOMAINS
                        .into_iter()
                        .filter(|domain| plan.required(*domain))
                        .map(|domain| scheduler.remaining(domain, now).min(plan.interval(domain)))
                        .chain(external)
                        .min();
                    assert_eq!(plan.minimum_wait(&scheduler, external, now), expected);
                }
            }
        }
    }
}
