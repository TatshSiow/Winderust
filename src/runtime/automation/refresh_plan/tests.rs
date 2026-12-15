use super::*;
use crate::{
    config::{InstanceLimitsRule, KeepRunningRule, ProcessRuleMode},
    cpu_topology::test_selection,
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

fn fixed_cpu_rules() -> Settings {
    use crate::config::{CpuAllocationRule, CpuLimiterRule};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    let fixed = CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\editor.exe".into(),
        focus_selection: test_selection(1),
        visible_window_selection: test_selection(1),
        background_selection: test_selection(1),
    };
    settings.cpu_sets_soft.enabled = true;
    settings.cpu_sets_soft.rules = vec![fixed.clone()];
    settings.processor_affinity_hard.enabled = true;
    settings.processor_affinity_hard.rules = vec![CpuAllocationRule {
        selector: r"C:\Apps\player.exe".into(),
        ..fixed
    }];
    settings.cpu_limiter.enabled = true;
    settings.cpu_limiter.rules = vec![CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".into(),
        focus_mode: ProcessRuleMode::Enabled,
        visible_window_mode: ProcessRuleMode::Enabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    }];
    settings
}

#[test]
fn adaptive_engine_watches_focus_only_for_tier_dependent_cpu_rules() {
    let mut settings = fixed_cpu_rules();
    settings.adaptive_engine.enabled = true;
    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    let check = |settings: &Settings, expected: bool| {
        assert_eq!(
            windows_event_watcher_mode(settings),
            expected.then_some(WindowsEventWatcherMode::Full)
        );
        assert_eq!(
            windows_event_wake_required(settings, WindowsAutomationEvent::ForegroundChanged),
            expected
        );
        assert!(!windows_event_wake_required(
            settings,
            WindowsAutomationEvent::WindowCreated
        ));
    };
    check(&settings, false);

    settings.processor_affinity_hard.rules[0].visible_window_selection = test_selection(2);
    check(&settings, true);
    settings.processor_affinity_hard.rules[0].visible_window_selection = test_selection(1);
    settings.cpu_limiter.rules[0].background_mode = ProcessRuleMode::Disabled;
    check(&settings, true);
    settings.cpu_limiter.rules[0].background_mode = ProcessRuleMode::Enabled;
    settings.battery_profile_mut().cpu_sets_soft.rules[0].focus_selection = test_selection(2);
    check(&settings, true);
}

#[test]
fn foreground_keeps_fixed_cpu_deadlines_and_wakes_only_affected_rules() {
    let mut settings = fixed_cpu_rules();
    settings.processor_affinity_hard.rules[0].visible_window_selection = test_selection(2);
    let runner = RuntimeCore::default();
    let now = Instant::now();
    let delay = Duration::from_millis(300);
    let remaining = |settings: &Settings, pending| {
        let mut plan = plan(settings, &runner, true, Default::default(), false);
        plan.cpu_limiter_release_pending = pending;
        let mut scheduler = RefreshScheduler::new(now + delay);
        scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);
        plan.apply_foreground(&mut scheduler, now, settings, &runner);
        [CpuSetsSoft, ProcessorAffinityHard, CpuLimiter].map(|domain| {
            assert!(plan.schedule.required(domain));
            scheduler.remaining(domain, now)
        })
    };
    assert_eq!(remaining(&settings, false), [delay, Duration::ZERO, delay]);
    assert_eq!(remaining(&settings, true)[2], Duration::ZERO);

    let battery = settings.battery_profile_mut();
    battery.cpu_sets_soft.rules[0].focus_selection = test_selection(2);
    battery.processor_affinity_hard.rules[0].visible_window_selection = test_selection(1);
    battery.cpu_limiter.rules[0].background_mode = ProcessRuleMode::Disabled;
    assert_eq!(
        remaining(battery, false),
        [Duration::ZERO, delay, Duration::ZERO]
    );
    assert_eq!(remaining(&settings, false), [delay, Duration::ZERO, delay]);
}

#[test]
fn focus_preserves_fixed_policy_deadlines_and_pairs_priority_with_efficiency() {
    let mut settings = Settings::default();
    settings.efficiency_mode.enabled = true;
    settings.efficiency_mode.foreground_detection_enabled = false;
    settings.process_priority.enabled = true;
    settings.process_priority.foreground_detection_enabled = false;
    settings.thread_priority.enabled = true;
    settings.thread_priority.foreground_detection_enabled = false;
    settings.memory_trim.enabled = true;
    settings.memory_trim.exclude_foreground = false;
    settings.memory_trim.exclude_visible_windows = false;
    let runner = RuntimeCore::default();
    let now = Instant::now();
    let delay = Duration::from_millis(250);
    let remaining = |settings: &Settings| {
        let plan = plan(settings, &runner, true, Default::default(), false);
        let mut scheduler = RefreshScheduler::new(now + delay);
        scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);
        plan.apply_foreground(&mut scheduler, now, settings, &runner);
        [EfficiencyMode, ProcessPriority, ThreadPriority, MemoryTrim].map(|domain| {
            assert!(plan.schedule.required(domain));
            scheduler.remaining(domain, now)
        })
    };
    assert!(!windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::ForegroundChanged
    ));
    assert!(windows_event_wake_required(
        &settings,
        WindowsAutomationEvent::WindowCreated
    ));
    assert_eq!(remaining(&settings), [delay; 4]);

    settings.efficiency_mode.foreground_detection_enabled = true;
    let due = Duration::ZERO;
    assert_eq!(remaining(&settings), [due, due, delay, delay]);
    settings.efficiency_mode.foreground_detection_enabled = false;
    settings.process_priority.visible_window_detection_enabled = true;
    settings.memory_trim.exclude_foreground = true;
    assert_eq!(remaining(&settings), [due, due, delay, due]);
    settings.process_priority.visible_window_detection_enabled = false;
    settings.thread_priority.foreground_detection_enabled = true;
    assert_eq!(remaining(&settings), [delay, delay, due, due]);
}

#[test]
fn shared_focus_events_preserve_exclusions_and_unrelated_plan_deadlines() {
    let mut settings = Settings::default();
    settings.thread_priority.enabled = true;
    settings.thread_priority.foreground_detection_enabled = false;
    settings.adaptive_engine.adaptive_processor_power_enabled = true;
    let runner = RuntimeCore::default();
    let now = Instant::now();
    let on_focus = |settings: &Settings| {
        assert!(windows_event_wake_required(
            settings,
            WindowsAutomationEvent::ForegroundChanged
        ));
        let plan = plan(settings, &runner, true, Default::default(), false);
        let mut scheduler = RefreshScheduler::new(now + Duration::from_secs(30));
        scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);
        plan.apply_foreground(&mut scheduler, now, settings, &runner);
        scheduler
    };
    assert!(on_focus(&settings).is_due(AdaptivePowerPlan, now));

    settings.adaptive_engine.adaptive_processor_power_enabled = false;
    settings.adaptive_engine.enabled = true;
    settings.by_time.enabled = true;
    settings.by_time.rules[0].power_plan_guid = Some("scheduled-plan".into());
    settings.memory_trim.enabled = true;
    settings.memory_trim.exclude_foreground = true;
    let scheduler = on_focus(&settings);
    assert!(scheduler.is_due(MemoryTrim, now));
    assert!(!scheduler.is_due(PowerPlanCheck, now));

    settings.by_focus.enabled = true;
    settings.by_focus.rules.push(crate::config::ByFocusRule {
        enabled: true,
        name: String::new(),
        selector: r"C:\Apps\editor.exe".into(),
        power_plan_guid: Some("focus-plan".into()),
    });
    assert!(on_focus(&settings).is_due(PowerPlanCheck, now));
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
fn timer_resolution_sleeps_only_after_a_confirmed_result_with_event_coverage() {
    let mut settings = Settings::default();
    settings.timer_resolution.enabled = true;
    settings
        .timer_resolution
        .rules
        .push(crate::config::TimerResolutionRule {
            enabled: true,
            selector: r"C:\Apps\editor.exe".into(),
            desired_100ns: 10_000,
        });
    let runner = RuntimeCore::default();
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut status = TimerResolutionSnapshot {
        enabled: true,
        ..Default::default()
    };
    let watched = plan(&settings, &runner, true, Default::default(), false);
    let later = now + Duration::from_secs(120);
    for event in [
        SchedulerEvent::ForegroundChanged,
        SchedulerEvent::SessionChanged,
        SchedulerEvent::PowerChanged,
        SchedulerEvent::SettingsChanged,
    ] {
        watched.schedule_timer_resolution(&mut scheduler, now, &status);
        assert_eq!(watched.schedule.minimum_wait(&scheduler, None, now), None);
        assert!(!watched.schedule.is_due(&scheduler, TimerResolution, later));
        scheduler.invalidate(event, now);
        assert!(watched.schedule.is_due(&scheduler, TimerResolution, now));
        status.requested_100ns = Some(10_000);
    }
    let mut assert_retry = |plan: &RefreshPlan, status: &TimerResolutionSnapshot| {
        plan.schedule_timer_resolution(&mut scheduler, now, status);
        assert_eq!(
            plan.schedule.minimum_wait(&scheduler, None, now),
            Some(TIMER_RESOLUTION_REFRESH_INTERVAL)
        );
    };
    assert_retry(
        &plan(&settings, &runner, false, Default::default(), false),
        &status,
    );
    status.observation_paused = true;
    assert_retry(&watched, &status);
    status.observation_paused = false;
    status.last_error = Some("release failed".into());
    assert_retry(&watched, &status);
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
