use super::*;
use crate::{
    config::{InstanceLimitsRule, KeepRunningRule},
    runtime::scheduler::{RefreshDomain::*, ALL_REFRESH_DOMAINS},
};

fn plan(
    settings: &Settings,
    runner: &RuntimeCore,
    watcher: bool,
    events: AutomationWakeEvents,
    hidden: bool,
) -> RefreshPlan {
    let wake = WakeSchedule::new(&events, &Default::default());
    RefreshPlan::new(
        PassInputs {
            configured: settings,
            settings,
            plugged_in: Some(true),
            watcher_active: watcher,
            hidden,
            settings_changed: events.settings_changed,
            newly_blocked: false,
            instance_balancing_reset: false,
            controller_poll_required: controller_activity_poll_required(settings),
            wake: &wake,
        },
        runner,
        &mut false,
    )
}

#[test]
fn losing_watcher_runs_cleanup_once_without_leaving_an_idle_poll() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.keep_running.enabled = true;
    settings
        .keep_running
        .rules
        .push(KeepRunningRule::new(r"C:\Apps\keep.exe".into()));
    settings.instance_limits.enabled = true;
    settings
        .instance_limits
        .rules
        .push(InstanceLimitsRule::new(r"C:\Apps\limit.exe".into()));
    let runner = RuntimeCore::default();
    let now = Instant::now();
    for watcher in [false, true] {
        let events = AutomationWakeEvents {
            windows_event_watcher_change: Some(if watcher {
                WindowsEventWatcherChange::Started
            } else {
                WindowsEventWatcherChange::Lost
            }),
            ..Default::default()
        };
        let mut plan = plan(&settings, &runner, watcher, events, false);
        let mut scheduler = RefreshScheduler::new(now);
        for domain in [KeepRunning, InstanceLimits, InstanceBalancing] {
            assert!(plan.schedule.is_due(&scheduler, domain, now), "{domain:?}");
            plan.schedule.schedule_next(&mut scheduler, domain, now);
        }
        let wait = plan.next_wait(
            &scheduler,
            &runner,
            now,
            None,
            CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL,
            false,
        );
        assert_eq!(wait, watcher.then_some(Duration::from_secs(1)));
        assert_eq!(plan.schedule.required(KeepRunning), watcher);
        assert_eq!(plan.schedule.required(InstanceLimits), watcher);
        assert!(!plan.schedule.required(InstanceBalancing));
    }
}

#[test]
fn temporary_sleep_timer_and_watcher_retirement_keep_the_worker_alive() {
    let settings = Settings::default();
    let mut runner = RuntimeCore::default();
    let now = Instant::now();
    let scheduler = RefreshScheduler::new(now);
    let mut plan = plan(&settings, &runner, false, Default::default(), false);
    let wait = |plan: &mut RefreshPlan, runner: &RuntimeCore, power, watcher| {
        plan.next_wait(
            &scheduler,
            runner,
            now,
            power,
            CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL,
            watcher,
        )
    };
    assert_eq!(wait(&mut plan, &runner, None, false), None);
    assert_eq!(
        wait(&mut plan, &runner, None, true),
        Some(TEMPORARY_SLEEP_WATCHER_RETIREMENT_INTERVAL)
    );
    runner.sleep_prevention_manager.set_temporary(
        TemporarySleepPrevention::KeepAwake,
        TemporarySleepPreventionDuration::from_minutes(1),
        now,
    );
    assert_eq!(
        wait(&mut plan, &runner, None, true),
        Some(Duration::from_secs(60))
    );
    let earlier = Some(Duration::from_millis(50));
    assert_eq!(wait(&mut plan, &runner, earlier, true), earlier);
}

#[test]
fn every_periodic_domain_has_a_cap_even_when_disabled_on_this_pass() {
    let runner = RuntimeCore::default();
    let mut settings = Settings::default();
    for (hidden, adaptive, expected) in [
        (false, false, VISIBLE_AUTOMATION_REFRESH_INTERVAL),
        (true, false, HIDDEN_AUTOMATION_REFRESH_INTERVAL),
        (true, true, ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL),
    ] {
        settings.adaptive_engine.enabled = adaptive;
        let plan = plan(&settings, &runner, false, Default::default(), hidden);
        for domain in ALL_REFRESH_DOMAINS {
            // Power Plan Control returns a dynamic delay. Reconciliation uses
            // the retry interval produced by the just-completed dispatch.
            if !matches!(domain, PowerPlanCheck | CpuAllocationReconciliation) {
                assert!(!plan.schedule.interval(domain).is_zero(), "{domain:?}");
            }
        }
        for domain in [
            CpuSetsSoft,
            ProcessorAffinityHard,
            ProcessPriority,
            AppSuspension,
        ] {
            assert_eq!(plan.schedule.interval(domain), expected, "{domain:?}");
        }
        assert_eq!(
            plan.schedule.interval(MemoryTrim),
            if hidden {
                MEMORY_TRIM_REFRESH_INTERVAL
            } else {
                VISIBLE_AUTOMATION_REFRESH_INTERVAL
            }
        );
        assert_eq!(
            plan.schedule.interval(CpuLimiter),
            CPU_LIMITER_REFRESH_INTERVAL
        );
    }
}
