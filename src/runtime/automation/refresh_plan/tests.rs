use super::*;
use crate::{
    config::{InstanceLimitsRule, KeepRunningRule, ProcessRuleMode},
    cpu_topology::test_selection,
    foreground::ProcessInfo,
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

fn row(id: u32) -> ProcessInfo {
    ProcessInfo {
        id,
        creation_time: Some(u64::from(id)),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: format!("{id}.exe"),
        image_path: Some(format!(r"C:\Apps\{id}.exe").into()),
    }
}

fn adaptive_with_running_app() -> (Settings, RuntimeCore) {
    use crate::config::{AdaptivePressureSource, ByRunningAppRule, ExecutableSelector};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings.adaptive_engine_process.pressure_source = AdaptivePressureSource::System;
    settings.by_running_app.enabled = true;
    settings.by_running_app.rules.push(ByRunningAppRule {
        enabled: true,
        name: "Game".into(),
        selector: ExecutableSelector::from_name("43.exe").unwrap(),
        power_plan_guid: Some("game-plan".into()),
    });
    let mut runner = RuntimeCore::default();
    runner
        .by_running_app_manager
        .use_catalog_for_candidate_reads = true;
    (settings, runner)
}

#[test]
fn game_entry_refreshes_a_cached_running_app_nonmatch_once_before_sampling() {
    use crate::{config::AdaptiveGameProfile, runtime::observations::ObservationSources};

    let (mut settings, mut runner) = adaptive_with_running_app();
    settings.adaptive_game_profiles.push(AdaptiveGameProfile {
        enabled: true,
        name: "Game".into(),
        executable_path: r"C:\Apps\41.exe".into(),
        background_app_cpu_threshold_percent: 15,
        cpu_recovery_threshold_percent: 5,
    });
    let mut earlier =
        CycleObservations::with_processes(vec![row(41), row(45)]).with_session_source(|| Some(1));
    runner.run_by_running_app_update(&settings, &mut earlier);
    let cached = runner.by_running_app_manager.selection();
    assert_eq!(*cached, crate::rules::RunningAppSelection::NoMatch);

    let plan = plan(&settings, &runner, true, Default::default(), false);
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now + Duration::from_secs(60));
    scheduler.invalidate(SchedulerEvent::ForegroundChanged, now);
    let mut refresh = RunningAppRefresh::default();
    assert!(!plan.running_app_due(&scheduler, now, None));
    assert!(refresh.adaptive_due(&plan, &mut scheduler, now, false, cached));

    // A windowless rule match joined between ordinary process discovery passes.
    static SCANS: AtomicU64 = AtomicU64::new(0);
    let pass = || {
        CycleObservations::with_sources(ObservationSources {
            process_entries: || {
                SCANS.fetch_add(1, Ordering::Relaxed);
                Ok(vec![row(41), row(43), row(45)])
            },
            process_metadata: |_, _| {},
            observed_process_executable_path: |process| process.image_path.clone(),
            current_session_id: || Some(1),
            foreground_process_id: || Some(41),
            visible_window_process_ids: || Some(BTreeSet::new()),
            ..Default::default()
        })
    };
    let mut entered = pass();
    let (deferred, reads) = runner.trace_adaptive_candidates(&settings, &plan.source, &mut entered);
    assert!(deferred.is_none() && reads.is_empty());
    runner.run_by_running_app_update(&settings, &mut entered);
    assert_eq!(SCANS.load(Ordering::Relaxed), 1);
    let winner = runner.by_running_app_manager.selection();
    assert_eq!(winner.winner(), Some((43, 43)));
    refresh.refreshed(&plan, &mut scheduler, now, winner);
    assert!(refresh.adaptive_due(&plan, &mut scheduler, now, false, winner));
    for _ in 0..2 {
        let (status, reads) =
            runner.trace_adaptive_candidates(&settings, &plan.source, &mut pass());
        assert!(!status.unwrap().observation_paused);
        assert_eq!(reads, [45]);
    }
}

#[test]
fn game_profile_tracks_source_loss_and_recovery_without_another_focus_event() {
    use crate::{
        config::{AdaptiveGameProfile, AdaptivePressureSource, PowerSourceProfile::*},
        runtime::observations::ObservationSources,
    };

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings.adaptive_engine_process.pressure_source = AdaptivePressureSource::System;
    settings
        .battery_profile_mut()
        .adaptive_game_profiles
        .push(AdaptiveGameProfile {
            enabled: true,
            name: "Game".into(),
            executable_path: r"C:\Apps\41.exe".into(),
            background_app_cpu_threshold_percent: 15,
            cpu_recovery_threshold_percent: 5,
        });
    let shared = super::super::tests::shared_automation_state(settings);
    let configured = Arc::clone(&shared.lock_state().settings);
    let mut runner = RuntimeCore::default();
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now + Duration::from_secs(60));
    static PATH_READS: AtomicU64 = AtomicU64::new(0);
    let game = Some((41, 15, 5));
    // All transitions precede the ordinary deadline. The foreground generation never changes.
    for (plugged_in, source, expected_game, path_reads) in [
        (Some(true), Some(PluggedIn), None, 0),
        (Some(false), Some(OnBattery), game, 1),
        (None, None, None, 1),
        (Some(false), Some(OnBattery), game, 2),
        (Some(true), Some(PluggedIn), None, 2),
    ] {
        let events = AutomationWakeEvents {
            power_changed: true,
            ..Default::default()
        };
        let changed = runner.note_settings(&configured, events, plugged_in);
        let wake = WakeSchedule::new(&events, &Default::default());
        wake.apply_events(&mut scheduler, now, &events, changed, false);
        let active = active_power_source_settings(&configured, plugged_in);
        let plan = RefreshPlan::new(
            PassInputs {
                configured: &configured,
                settings: active,
                plugged_in,
                watcher_active: true,
                hidden: false,
                settings_changed: changed,
                newly_blocked: false,
                instance_balancing_reset: false,
                controller_poll_required: false,
                wake: &wake,
            },
            &runner,
            &mut false,
        );
        assert!(plan.schedule.is_due(&scheduler, AdaptiveEngineProcess, now));
        let waiting = plan.source.adaptive_engine_process_waits_for_source;
        assert_eq!(waiting, source.is_none());
        if waiting {
            assert_eq!(
                plan.schedule.interval(AdaptiveEngineProcess),
                POWER_SOURCE_RECHECK_INTERVAL
            );
        }
        let mut cycle = CycleObservations::with_sources(ObservationSources {
            process_entries: || Ok(vec![row(41), row(45)]),
            process_metadata: |_, _| {},
            observed_process_executable_path: |process| {
                assert_eq!(process.id, 41);
                PATH_READS.fetch_add(1, Ordering::Relaxed);
                process.image_path.clone()
            },
            current_session_id: || Some(1),
            foreground_process_id: if waiting {
                || panic!("requested foreground during a power source outage")
            } else {
                || Some(41)
            },
            visible_window_process_ids: || Some(BTreeSet::new()),
            ..Default::default()
        });
        // Trace eligible reads without supplying CPU samples that could trigger a restraint.
        let (status, reads) = runner.trace_adaptive_candidates(active, &plan.source, &mut cycle);
        let expected: &[u32] = if waiting { &[] } else { &[45] };
        assert_eq!(reads, expected);
        assert_eq!(PATH_READS.load(Ordering::Relaxed), path_reads);
        runner.publish_adaptive_engine_process_status(
            &shared,
            active_power_source(plugged_in),
            (!waiting).then_some(active),
            status,
        );
        let features = Arc::clone(&shared.lock_state().status.feature_status);
        let published = &features.adaptive_engine_process;
        assert_eq!(published.source, source);
        assert_eq!(published.game_match, expected_game);
        assert_eq!(published.waiting_for_power_source, waiting);
        assert_eq!(published.observation_paused, waiting);
        assert_eq!(
            (published.adjusted_processes, published.failed_processes),
            (0, 0)
        );
        assert!(!runner.has_managed_process_control_state());
        plan.schedule
            .schedule_next(&mut scheduler, AdaptiveEngineProcess, now);
        assert!(!plan.schedule.is_due(&scheduler, AdaptiveEngineProcess, now));
    }
}

#[test]
fn by_running_app_session_recovery_traces_adaptive_candidates() {
    static READS: AtomicU64 = AtomicU64::new(0);
    let pass = || {
        CycleObservations::with_processes(vec![row(41), row(43), row(45)])
            .with_foreground_source(|| Some(41))
            .with_visible_windows(BTreeSet::new())
            .with_session_source(|| (READS.fetch_add(1, Ordering::Relaxed) != 1).then_some(1))
    };
    let (mut settings, mut runner) = adaptive_with_running_app();
    settings.process_priority.enabled = true;

    let mut healthy = pass();
    let selection = runner
        .run_by_running_app_update(&settings, &mut healthy)
        .unwrap();
    assert_eq!(selection.target_guid.as_deref(), Some("game-plan"));
    assert_eq!(runner.by_running_app_manager.active_process_id(), Some(43));
    let plan = plan(&settings, &runner, true, Default::default(), false);
    let (_, reads) = runner.trace_adaptive_candidates(&settings, &plan.source, &mut healthy);
    assert_eq!(reads, [45]);
    println!("S1 healthy selection, selected=43, sampled={reads:?}");
    assert_eq!(READS.load(Ordering::Relaxed), 1);

    // Ordinary deadline, with no settings change or intervening invalidation.
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let schedule = &plan.schedule;
    let mut refresh = RunningAppRefresh::default();
    assert!(plan.adaptive_uses_running_app);
    let mut failed = pass();
    assert!(schedule.is_due(&scheduler, ProcessPriority, now));
    assert!(
        runner
            .run_process_priority_update(&settings, false, &mut failed)
            .observation_paused
    );
    schedule.schedule_next(&mut scheduler, ProcessPriority, now);
    assert!(schedule.is_due(&scheduler, AdaptiveEngineProcess, now));
    assert!(schedule.is_due(&scheduler, ByRunningApp, now));
    assert!(!refresh.adaptive_due(
        &plan,
        &mut scheduler,
        now,
        true,
        runner.by_running_app_manager.selection()
    ));
    let lost = runner
        .run_by_running_app_update(&settings, &mut failed)
        .unwrap();
    assert!(!lost.observation_known);
    let unknown = runner.by_running_app_manager.selection();
    assert!(unknown.is_unknown());
    refresh.refreshed(&plan, &mut scheduler, now, unknown);
    assert_eq!(READS.load(Ordering::Relaxed), 2);

    // A separate pass pauses existing claims once. No new session read until the retry.
    assert!(refresh.adaptive_due(&plan, &mut scheduler, now, false, unknown));
    let (status, reads) = runner.trace_adaptive_candidates(&settings, &plan.source, &mut pass());
    assert!(status.unwrap().observation_paused && reads.is_empty());
    assert_eq!(READS.load(Ordering::Relaxed), 2);
    assert_eq!(
        scheduler.remaining(AdaptiveEngineProcess, now),
        Duration::MAX
    );
    println!("S1 session unavailable, Process Priority and Adaptive paused, sampled={reads:?}");

    let next = now + Duration::from_secs(1);
    assert!(schedule.is_due(&scheduler, ByRunningApp, next));
    assert!(!refresh.adaptive_due(
        &plan,
        &mut scheduler,
        next,
        true,
        runner.by_running_app_manager.selection()
    ));
    runner.run_by_running_app_update(&settings, &mut pass());
    let recovered = runner.by_running_app_manager.selection();
    assert_eq!(recovered.winner(), Some((43, 43)));
    refresh.refreshed(&plan, &mut scheduler, next, recovered);
    assert_eq!(READS.load(Ordering::Relaxed), 3);
    assert!(!schedule.is_due(&scheduler, ByRunningApp, next));
    assert!(!plan.running_app_due(&scheduler, next, None));
    assert!(!plan.running_app_due(&scheduler, next, Some(false)));
    assert!(plan.running_app_due(&scheduler, next, Some(true)));
    assert!(refresh.adaptive_due(&plan, &mut scheduler, next, false, recovered));
    let (status, reads) = runner.trace_adaptive_candidates(&settings, &plan.source, &mut pass());
    let status = status.unwrap();
    assert!(status.cpu_pressure_restraint_active && !status.observation_paused);
    assert_eq!(reads, [45]);
    assert_eq!(READS.load(Ordering::Relaxed), 4);
    schedule.schedule_next(&mut scheduler, AdaptiveEngineProcess, next);
    assert!(!schedule.is_due(&scheduler, AdaptiveEngineProcess, next));
    println!(
        "S1 Adaptive at +{:?}, after selection refresh, selected=43, sampled={reads:?}",
        next - now
    );

    // Call Adaptive directly with the newly observed rows. This skips the
    // scheduler's precheck, as when Adaptive itself requests the first catalog.
    for replacement_pid in [43, 44] {
        let replacement = ProcessInfo {
            id: replacement_pid,
            creation_time: Some(100 + u64::from(replacement_pid)),
            ..row(43)
        };
        let mut changed = CycleObservations::with_processes(vec![row(41), replacement, row(45)])
            .with_foreground_source(|| Some(41))
            .with_visible_windows(BTreeSet::new())
            .with_session_source(|| Some(1));
        let previous = runner.by_running_app_manager.selection().winner().unwrap();
        let (deferred, reads) =
            runner.trace_adaptive_candidates(&settings, &plan.source, &mut changed);
        assert!(deferred.is_none());
        assert_eq!(changed.process_generation_lost(previous), Some(true));
        assert!(reads.is_empty(), "sampled before reselection: {reads:?}");
        runner.run_by_running_app_update(&settings, &mut changed);
        assert_eq!(
            runner.by_running_app_manager.active_process_id(),
            Some(replacement_pid)
        );
        let (_, reads) = runner.trace_adaptive_candidates(&settings, &plan.source, &mut changed);
        assert_eq!(reads, [45]);
        println!(
            "S4 first catalog deferred, refreshed winner={replacement_pid}, sampled={reads:?}"
        );
    }
}

#[test]
fn failed_running_app_selection_has_one_bounded_retry_and_keeps_cleanup_deadlines() {
    use crate::rules::RunningAppSelection::{NoMatch, Unknown};
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings.by_running_app.enabled = true;
    settings
        .by_running_app
        .rules
        .push(crate::config::ByRunningAppRule {
            enabled: true,
            name: "Game".into(),
            selector: crate::config::ExecutableSelector::from_name("game.exe").unwrap(),
            power_plan_guid: Some("game-plan".into()),
        });
    let runner = RuntimeCore::default();
    let active = plan(&settings, &runner, true, Default::default(), false);
    assert!(active.adaptive_uses_running_app);
    let mut now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut refresh = RunningAppRefresh::default();
    let cleanup = now + Duration::from_secs(180);
    scheduler.schedule_now(CpuAllocationReconciliation, cleanup);
    for (attempt, seconds) in [1, 2, 4, 8, 15, 15, 15, 15, 15, 15, 15, 15]
        .into_iter()
        .enumerate()
    {
        assert!(active.schedule.is_due(&scheduler, ByRunningApp, now));
        refresh.refreshed(&active, &mut scheduler, now, &Unknown);
        assert_eq!(
            scheduler.remaining(ByRunningApp, now),
            Duration::from_secs(seconds)
        );
        assert_eq!(
            refresh.adaptive_due(&active, &mut scheduler, now, false, &Unknown),
            attempt == 0
        );
        scheduler.schedule_now(AdaptiveEngineProcess, now);
        assert!(!refresh.adaptive_due(&active, &mut scheduler, now, false, &Unknown));
        assert_eq!(
            scheduler.remaining(AdaptiveEngineProcess, now),
            Duration::MAX
        );
        assert_eq!(
            scheduler.remaining(CpuAllocationReconciliation, now),
            cleanup - now
        );
        now += Duration::from_secs(seconds);
    }
    refresh.context_changed();
    refresh.refreshed(&active, &mut scheduler, now, &Unknown);
    assert_eq!(
        scheduler.remaining(ByRunningApp, now),
        Duration::from_secs(1)
    );
    refresh.refreshed(&active, &mut scheduler, now, &NoMatch);
    let deadline = now + scheduler.remaining(ByRunningApp, now);
    let forced = deadline - Duration::from_millis(100);
    refresh.session_failed(true);
    refresh.refreshed(&active, &mut scheduler, forced, &Unknown);
    assert_eq!(
        scheduler.remaining(ByRunningApp, forced),
        Duration::from_millis(100)
    );
    assert_eq!(
        scheduler.remaining(AdaptiveEngineProcess, forced),
        Duration::MAX
    );
    assert!(!refresh.adaptive_due(&active, &mut scheduler, forced, false, &Unknown));
    settings.adaptive_engine.enabled = false;
    let disabled = plan(
        &settings,
        &runner,
        true,
        AutomationWakeEvents {
            settings_changed: true,
            ..Default::default()
        },
        false,
    );
    assert!(!disabled.adaptive_uses_running_app);
    scheduler.invalidate(SchedulerEvent::SettingsChanged, now);
    assert!(refresh.adaptive_due(&disabled, &mut scheduler, now, true, &Unknown));
    refresh.refreshed(&disabled, &mut scheduler, now, &Unknown);
    assert_eq!(
        scheduler.remaining(ByRunningApp, now),
        disabled.schedule.interval(ByRunningApp)
    );
    assert_eq!(refresh.retry_seconds, 0);
    refresh.refreshed(&active, &mut scheduler, now, &NoMatch);
    assert!(!refresh.paused);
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
fn timer_resolution_retries_unresolved_rules_without_another_focus_event() {
    use crate::config::{
        executable_identity::ComparisonFixture, ExecutableSelector, TimerResolutionRule,
    };

    let mut settings = Settings::default();
    settings.timer_resolution.enabled = true;
    settings.timer_resolution.rules = vec![
        TimerResolutionRule {
            enabled: true,
            selector: ExecutableSelector::from_name("editor.exe").unwrap(),
            desired_100ns: 30_000,
        },
        TimerResolutionRule {
            enabled: true,
            selector: r"C:\APPS\EDITOR.EXE".into(),
            desired_100ns: 10_000,
        },
    ];
    let watched = plan(
        &settings,
        &RuntimeCore::default(),
        true,
        Default::default(),
        false,
    );
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut manager = TimerResolutionManager::default();
    let mut controller = TimerResolutionController::simulated();
    let mut log = ActionLog::default();
    let mut observe = |path| {
        let identity = ComparisonFixture {
            name: Some(true),
            path,
        };
        manager.update(
            &mut controller,
            &settings.timer_resolution,
            &settings.advanced.process_guard,
            true,
            Some((r"C:\Apps\editor.exe", &identity)),
            &mut log,
        )
    };

    // A previously verified name rule owns the period. An unresolved exact path
    // must release it and keep retrying while the same app remains foreground.
    assert_eq!(observe(Some(false)).requested_100ns, Some(30_000));
    let paused = observe(None);
    assert!(paused.observation_paused);
    assert_eq!(paused.requested_100ns, None);
    assert!(paused.last_error.is_none());
    watched.schedule_timer_resolution(&mut scheduler, now, &paused);
    let due = now + TIMER_RESOLUTION_REFRESH_INTERVAL;
    assert!(!watched
        .schedule
        .is_due(&scheduler, TimerResolution, due - Duration::from_millis(1)));
    assert!(watched.schedule.is_due(&scheduler, TimerResolution, due));

    let recovered = observe(Some(true));
    assert!(!recovered.observation_paused);
    assert_eq!(recovered.requested_100ns, Some(10_000));
    assert!(recovered.last_error.is_none());
    watched.schedule_timer_resolution(&mut scheduler, due, &recovered);
    assert!(!watched
        .schedule
        .is_due(&scheduler, TimerResolution, due + Duration::from_secs(120)));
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
