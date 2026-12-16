use super::{
    shared_automation_state, CycleObservations, PassInputs, PriorityDispatch, RefreshPlan,
    RefreshScheduler, RuntimeCore, Settings, WakeSchedule,
};
use crate::{
    control::{
        priority_efficiency::{
            PowerThrottlingState, PriorityClassValue, PriorityEfficiencyPlatform,
            WindowsPriorityEfficiencyPlatform,
        },
        process::open_process_for_property_query,
    },
    foreground::{
        capture_process_action_target, process_list::observe_policy_process_metadata, ProcessInfo,
    },
    win_util::WinHandle,
};
use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, NORMAL_PRIORITY_CLASS};

mod identity;

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn priority_plan(settings: &Settings, runner: &RuntimeCore) -> RefreshPlan {
    priority_plan_for_pass(settings, runner, false)
}

fn priority_plan_for_pass(
    settings: &Settings,
    runner: &RuntimeCore,
    settings_changed: bool,
) -> RefreshPlan {
    let wake = WakeSchedule::new(&Default::default(), &Default::default());
    RefreshPlan::new(
        PassInputs {
            configured: settings,
            settings,
            plugged_in: Some(true),
            watcher_active: true,
            hidden: false,
            settings_changed,
            newly_blocked: false,
            instance_balancing_reset: false,
            controller_poll_required: false,
            wake: &wake,
        },
        runner,
        &mut false,
    )
}

#[test]
#[ignore = "Stops two owned suspended Windows processes, one per selection deadline"]
fn native_stop_tree_rechecks_the_selected_generation_after_confirmed_exit() -> Result<(), String> {
    use super::{
        ByRunningAppRule, ExecutableSelector, ProcessControlCommand, RefreshDomain::*,
        RunningAppRefresh,
    };
    use crate::rules::RunningAppSelection;
    use std::sync::mpsc::sync_channel;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    let image = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join("System32")
        .join("PING.EXE");
    for due in [true, false] {
        let mut child = OwnedChild(
            Command::new(&image)
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()
                .map_err(|e| e.to_string())?,
        );
        let target = capture_process_action_target(child.0.id(), &image, false)
            .map_err(|e| e.to_string())?;
        let winner = (target.id, target.creation_time);
        // Limit the rule to our own child even if another ping is running.
        let catalog = || -> Result<_, String> {
            let mut rows = crate::foreground::list_processes_with_paths()?;
            rows.retain(|row| row.id == winner.0);
            Ok(CycleObservations::with_processes(rows))
        };
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.allow_cross_session_process_control = false;
        settings.adaptive_engine.enabled = true;
        settings
            .adaptive_engine_process
            .cpu_pressure_restraint_enabled = true;
        settings.by_running_app.enabled = true;
        settings.by_running_app.rules.push(ByRunningAppRule {
            enabled: true,
            name: "Owned child".into(),
            selector: ExecutableSelector::from_name(&target.name).unwrap(),
            power_plan_guid: Some("test-plan".into()),
        });
        let shared = shared_automation_state(settings.clone());
        let mut runner = RuntimeCore::default();
        runner
            .by_running_app_manager
            .use_catalog_for_candidate_reads = true;
        let mut stale = catalog()?;
        runner.run_by_running_app_update(&settings, &mut stale);
        assert_eq!(
            runner.by_running_app_manager.selection().winner(),
            Some(winner)
        );
        let plan = priority_plan(&settings, &runner);
        assert!(plan.adaptive_uses_running_app);
        let now = Instant::now();
        let mut scheduler = RefreshScheduler::new(now);
        let mut refresh = RunningAppRefresh::default();
        if !due {
            scheduler.schedule_after(ByRunningApp, now, Duration::from_secs(60));
        }
        let scheduled =
            plan.running_app_due(&scheduler, now, stale.process_generation_lost(winner));
        assert_eq!(scheduled, due);
        let (result, reply) = sync_channel(1);
        runner.run_process_control_commands(
            &shared,
            [
                ProcessControlCommand::StopTreeIntent {
                    roots: vec![target.clone()],
                },
                ProcessControlCommand::StopProcesses {
                    targets: vec![target],
                    result,
                },
            ]
            .into(),
            &mut stale,
        );
        assert_eq!(
            reply.try_recv().unwrap().unwrap().into_termination_result(),
            Ok(1)
        );
        // A successful request alone does not establish that the process has exited.
        let timeout = Instant::now() + Duration::from_secs(5);
        while child.0.try_wait().map_err(|e| e.to_string())?.is_none() {
            assert!(Instant::now() < timeout, "child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stale.process_generation_lost(winner), Some(false));
        if scheduled {
            runner.run_by_running_app_update(&settings, &mut stale);
            refresh.refreshed(
                &plan,
                &mut scheduler,
                now,
                runner.by_running_app_manager.selection(),
            );
        }
        assert_eq!(
            runner.by_running_app_manager.selection().winner(),
            Some(winner)
        );
        assert!(!plan.schedule.is_due(&scheduler, ByRunningApp, now));

        let mut fresh = catalog()?;
        let lost = fresh.process_generation_lost(winner);
        assert_eq!(lost, Some(true));
        let reselect = plan.running_app_due(&scheduler, now, lost);
        assert!(reselect);
        assert!(!refresh.adaptive_due(
            &plan,
            &mut scheduler,
            now,
            reselect,
            runner.by_running_app_manager.selection()
        ));
        runner.run_by_running_app_update(&settings, &mut fresh);
        let selection = runner.by_running_app_manager.selection();
        assert_eq!(*selection, RunningAppSelection::NoMatch);
        refresh.refreshed(&plan, &mut scheduler, now, selection);
        assert!(refresh.adaptive_due(&plan, &mut scheduler, now, false, selection));
        println!(
            "S4 stop due={due}, exit confirmed, stale winner retained, fresh selection cleared"
        );
    }
    Ok(())
}

#[test]
fn shared_priority_checks_avoid_extra_wakes_without_skips_and_require_a_complete_pass() {
    use super::RefreshDomain::*;
    for all_enabled in [false, true] {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.io_priority.enabled = true;
        settings.io_priority.visible_window_detection_enabled = true;
        settings.dynamic_priority_boost.enabled = all_enabled;
        settings.gpu_priority.enabled = all_enabled;
        let shared = shared_automation_state(settings.clone());
        let mut runner = RuntimeCore::default();
        let plan = priority_plan(&settings, &runner);
        // The only catalog row is the test runner, always excluded from mutation.
        let pid = std::process::id();
        let process = ProcessInfo {
            id: pid,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: false,
            name: "test.exe".into(),
            image_path: Some(r"C:\test.exe".into()),
        };
        let base = Instant::now() + Duration::from_secs(60);
        let mut scheduler = RefreshScheduler::new(base);
        let pass = |runner: &mut RuntimeCore,
                    scheduler: &mut RefreshScheduler,
                    ms,
                    focus_only,
                    foreground| {
            let mut observations = CycleObservations::with_adaptive_cpu_sample(
                vec![process.clone()],
                foreground,
                None,
            )
            .with_visible_windows(Default::default());
            PriorityDispatch {
                settings: &settings,
                shared: &shared,
                plan: &plan,
                now: base + Duration::from_millis(ms),
                focus_only,
            }
            .after_adaptive(runner, scheduler, &mut observations);
            assert!(!observations.reuse_priority_checks());
            assert!(!observations.priority_check_reused());
        };
        pass(&mut runner, &mut scheduler, 0, false, Some(pid));
        let deadline = base + Duration::from_secs(1);
        assert_eq!(
            runner.priority_checks.map(|c| c.reuse_until),
            Some(deadline)
        );
        for ms in [100, 999] {
            let now = base + Duration::from_millis(ms);
            plan.apply_foreground(&mut scheduler, now, &settings, &runner);
            pass(&mut runner, &mut scheduler, ms, true, Some(pid));
            assert_eq!(
                runner.priority_checks.map(|c| c.reuse_until),
                Some(now + Duration::from_secs(1))
            );
            for domain in [IoPriority, DynamicPriorityBoost, GpuPriority] {
                if plan.schedule.required(domain) {
                    assert_eq!(
                        scheduler.remaining(domain, now),
                        plan.schedule.interval(domain)
                    );
                }
            }
        }
        plan.apply_foreground(&mut scheduler, deadline, &settings, &runner);
        pass(&mut runner, &mut scheduler, 1000, true, Some(pid));
        assert_eq!(
            runner.priority_checks.map(|c| c.reuse_until),
            Some(deadline + Duration::from_secs(1))
        );
        assert_eq!(
            scheduler.remaining(IoPriority, deadline),
            plan.schedule.interval(IoPriority)
        );
        if all_enabled {
            scheduler.schedule_now(IoPriority, deadline);
            pass(&mut runner, &mut scheduler, 1100, true, Some(pid));
            assert_eq!(runner.priority_checks, None);
            assert_eq!(
                scheduler.remaining(GpuPriority, deadline),
                plan.schedule.interval(GpuPriority)
            );
        }
        plan.apply_foreground(&mut scheduler, deadline, &settings, &runner);
        pass(&mut runner, &mut scheduler, 1200, true, None);
        assert_eq!(runner.priority_checks, None);
    }
}

#[test]
#[ignore = "changes and restores Dynamic Priority Boost on suspended disposable Windows processes"]
fn window_changes_preserve_background_ownership_and_match_full_checks() -> Result<(), String> {
    use crate::{
        config::ProcessDynamicPriorityBoostSetting as Boost,
        control::dynamic_priority_boost::{
            current_dynamic_priority_boost_state, DynamicPriorityBoostController,
            DynamicPriorityBoostState::{Disabled, Enabled},
        },
    };
    use windows_sys::Win32::System::{
        Threading::{GetCurrentThread, CREATE_SUSPENDED},
        WindowsProgramming::QueryThreadCycleTime,
    };

    fn cycles() -> Result<u64, String> {
        let mut value = 0;
        // SAFETY: The pseudo-handle refers to this thread and the output is writable.
        if unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut value) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(value)
    }

    let system =
        PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?).join("System32");
    let mut children = Vec::new();
    let mut targets = Vec::new();
    for name in ["PING.EXE", "whoami.exe"]
        .into_iter()
        .chain(std::iter::repeat_n("hostname.exe", 8))
    {
        let image = system.join(name);
        let child = OwnedChild(
            Command::new(&image)
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | NORMAL_PRIORITY_CLASS)
                .spawn()
                .map_err(|e| e.to_string())?,
        );
        targets.push(
            capture_process_action_target(child.0.id(), &image, false)
                .map_err(|e| e.to_string())?,
        );
        children.push(child);
    }
    let mut rows = crate::foreground::list_processes_with_paths()?;
    rows.retain(|row| targets.iter().any(|target| target.id == row.id));
    assert_eq!(rows.len(), targets.len());
    let read = || {
        targets
            .iter()
            .map(|target| current_dynamic_priority_boost_state(target, false))
            .collect::<Result<Vec<_>, _>>()
    };
    let original = read()?;
    let mut settings = Settings::default();
    settings.general.allow_cross_session_process_control = false;
    let policy = &mut settings.dynamic_priority_boost;
    policy.enabled = true;
    policy.foreground_detection_enabled = true;
    policy.visible_window_detection_enabled = true;
    policy.foreground_boost = Boost::Enabled;
    policy.visible_window_boost = Boost::Disabled;
    policy.background_boost = Boost::Disabled;
    let mut reference = Vec::new();
    for incremental in [false, true] {
        let shared = shared_automation_state(settings.clone());
        let mut runner = RuntimeCore::default();
        let plan = priority_plan(&settings, &runner);
        let base = Instant::now() + Duration::from_secs(60);
        let mut scheduler = RefreshScheduler::new(base);
        let mut external = DynamicPriorityBoostController::default();
        let mut visibility = None;
        for (step, (ms, focus)) in [
            (0, 0),
            (100, 1),
            (200, 1),
            (300, 0),
            (400, 1),
            (999, 1),
            (1100, 1),
            (1200, 0),
            (2100, 1),
        ]
        .into_iter()
        .enumerate()
        {
            let now = base + Duration::from_millis(ms);
            if ms == 999 {
                external
                    .apply_process_list_action(&targets[2], Enabled, false, &Default::default())
                    .map_err(|e| e.to_string())?;
                assert_eq!(read()?[2], Enabled);
            }
            if !incremental || ms != 1100 {
                plan.apply_foreground(&mut scheduler, now, &settings, &runner);
            }
            let mut pass = CycleObservations::with_adaptive_cpu_sample(
                rows.clone(),
                Some(targets[focus].id),
                None,
            )
            .with_visible_windows([targets[0].id, targets[1].id].into());
            let start_cycles = cycles()?;
            let start = Instant::now();
            pass.capture_priority_windows(plan.priority.needs_visible_windows(&settings));
            let focus_only = incremental && ms != 0 && ms != 1100;
            if focus_only {
                pass.begin_priority_visibility(visibility.take());
            }
            PriorityDispatch {
                settings: &settings,
                shared: &shared,
                plan: &plan,
                now,
                focus_only,
            }
            .after_adaptive(&mut runner, &mut scheduler, &mut pass);
            visibility = pass.take_priority_visibility();
            let elapsed_ns = start.elapsed().as_nanos();
            let cpu_cycles = cycles()? - start_cycles;
            println!(
                "incremental={incremental} ms={ms} elapsed_ns={elapsed_ns} cycles={cpu_cycles}"
            );
            let actual = read()?;
            let domain = super::RefreshDomain::DynamicPriorityBoost;
            let reused = incremental && ((1..1000).contains(&ms) || ms == 1200);
            assert_eq!(pass.priority_check_reused(), reused);
            let remaining = if reused {
                let deadline = if ms == 1200 { 2200 } else { 1100 };
                Duration::from_millis(deadline - ms)
            } else {
                plan.schedule.interval(domain)
            };
            assert_eq!(scheduler.remaining(domain, now), remaining);
            let mut expected = vec![Disabled; targets.len()];
            expected[focus] = Enabled;
            if incremental && ms == 999 {
                // The unchanged background process is deliberately left alone until verification.
                expected[2] = Enabled;
            } else if incremental {
                assert_eq!(actual, reference[step]);
            }
            assert_eq!(actual, expected);
            if !incremental {
                reference.push(actual);
            }
        }
        external.shutdown()?;
        runner.shutdown()?;
        assert_eq!(read()?, original);
    }
    Ok(())
}

#[test]
#[ignore = "switches focus and verifies thread priorities on one suspended disposable process"]
fn thread_priority_follows_focus_and_restores_on_exit() -> Result<(), String> {
    use crate::{
        config::ProcessThreadPrioritySetting::{AboveNormal, BelowNormal},
        control::thread_priority::{
            current_process_thread_priority, ThreadInventory, ThreadPriorityController,
        },
    };
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    let image = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join(r"System32\PING.EXE");
    let child = OwnedChild(
        Command::new(&image)
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | NORMAL_PRIORITY_CLASS)
            .spawn()
            .map_err(|error| error.to_string())?,
    );
    let pid = child.0.id();
    let target = capture_process_action_target(pid, &image, false).map_err(|e| e.to_string())?;
    let current = std::process::id();
    let mut rows = crate::foreground::list_processes_with_paths()?;
    rows.retain(|process| process.id == pid || process.id == current);
    assert_eq!(rows.len(), 2);
    let read = || current_process_thread_priority(&target, false, &mut ThreadInventory::default());
    let original = read()?.ok_or("Expected one suspended thread")?;
    let mut settings = Settings::default();
    settings.general.allow_cross_session_process_control = false;
    let policy = &mut settings.thread_priority;
    policy.enabled = true;
    policy.foreground_detection_enabled = true;
    policy.visible_window_detection_enabled = false;
    policy.child_protection.focused_app_children = false;
    policy.foreground_priority = AboveNormal;
    policy.background_priority = BelowNormal;
    policy.preserve_foreground_priority = false;
    policy.preserve_background_priority = false;
    let mut runner = RuntimeCore::default();
    for round in 0..8 {
        let (focus, expected) = if round % 2 == 0 {
            (pid, AboveNormal)
        } else {
            (current, BelowNormal)
        };
        let mut pass = CycleObservations::with_adaptive_cpu_sample(rows.clone(), Some(focus), None);
        let start = Instant::now();
        let (result, _) =
            runner.run_thread_priority_update(&settings, false, &mut pass, start, true);
        let elapsed = start.elapsed();
        assert_eq!(result.failed_processes, 0, "{result:?}");
        assert_eq!(read()?, Some(expected), "{result:?}");
        println!("switch={round} reconciliation_us={}", elapsed.as_micros());
    }
    // Compare identical focus notifications with and without the bounded shortcut.
    // Each series also changes the effective rule before the original deadline.
    for incremental in [false, true] {
        let base = Instant::now();
        let mut external = ThreadPriorityController::default();
        for ms in [0, 100, 250, 500, 750, 999, 1000] {
            let (focus, expected) = if ms < 500 {
                (pid, AboveNormal)
            } else {
                (current, BelowNormal)
            };
            let mut pass =
                CycleObservations::with_adaptive_cpu_sample(rows.clone(), Some(focus), None);
            if ms == 999 {
                // A separate owner changes the actual priority without changing this runner's policy.
                external
                    .apply_process_list_action(&target, original, false, &Default::default())
                    .map_err(|error| error.to_string())?;
                assert_eq!(read()?, Some(original));
            }
            let start = Instant::now();
            let (status, due) = runner.run_thread_priority_update(
                &settings,
                false,
                &mut pass,
                base + Duration::from_millis(ms),
                incremental && ms != 0,
            );
            let elapsed = start.elapsed();
            assert_eq!(status.failed_processes, 0, "{status:?}");
            assert_eq!(
                due,
                (incremental && ms > 0 && ms < 1000).then_some(base + Duration::from_secs(1))
            );
            assert_eq!(
                read()?,
                Some(if incremental && ms == 999 {
                    original
                } else {
                    expected
                })
            );
            println!(
                "incremental={incremental} ms={ms} elapsed_us={}",
                elapsed.as_micros()
            );
        }
        external.shutdown()?;
    }
    runner.shutdown()?;
    assert_eq!(read()?, Some(original));
    Ok(())
}

fn owned_priority_process() -> Result<(OwnedChild, ProcessInfo, WinHandle), String> {
    let image = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join(r"System32\PING.EXE");
    let mut child = OwnedChild(
        Command::new(&image)
            .args(["-n", "60", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
            .stdout(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let target = loop {
        match capture_process_action_target(child.0.id(), &image, false) {
            Ok(target) => break target,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => return Err(error.to_string()),
        }
    };
    let mut process = ProcessInfo {
        id: target.id,
        creation_time: None,
        parent_id: Some(std::process::id()),
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: target.name.clone(),
        image_path: None,
    };
    observe_policy_process_metadata(&mut process, true);
    assert_eq!(process.creation_time, Some(target.creation_time));
    assert!(child
        .0
        .try_wait()
        .map_err(|error| error.to_string())?
        .is_none());
    let handle = open_process_for_property_query(&target, false).map_err(|e| e.to_string())?;
    Ok((child, process, handle))
}

// The display flag alone cannot show whether the original power mask was restored.
fn priority_and_power(handle: &WinHandle) -> Result<(u32, PowerThrottlingState), String> {
    let mut platform = WindowsPriorityEfficiencyPlatform;
    Ok((
        platform.query_priority(handle).map_err(|e| e.to_string())?,
        platform.query_power(handle).map_err(|e| e.to_string())?,
    ))
}

fn background_priority_settings() -> Settings {
    let mut settings = Settings::default();
    settings.general.allow_cross_session_process_control = false;
    settings.process_priority.enabled = true;
    settings.process_priority.foreground_detection_enabled = false;
    settings.process_priority.visible_window_detection_enabled = false;
    settings.process_priority.background_priority = PriorityClassValue::BelowNormal.setting();
    settings.process_priority.preserve_background_priority = false;
    settings.efficiency_mode.enabled = true;
    settings.efficiency_mode.foreground_detection_enabled = false;
    settings.efficiency_mode.visible_window_detection_enabled = false;
    settings.efficiency_mode.background_efficiency_mode = true;
    settings
}

fn dispatch_priority_settings(
    runner: &mut RuntimeCore,
    scheduler: &mut RefreshScheduler,
    settings: &Settings,
    shared: &super::SharedAutomationState,
    observations: &mut CycleObservations,
) {
    let now = Instant::now();
    scheduler.invalidate(super::SchedulerEvent::SettingsChanged, now);
    let plan = priority_plan_for_pass(settings, runner, true);
    runner.action_log.clear();
    PriorityDispatch {
        settings,
        shared,
        plan: &plan,
        now,
        focus_only: false,
    }
    .before_adaptive(runner, scheduler, observations);
}

#[test]
#[ignore = "changes and restores priority and Efficiency Mode on an owned Windows process"]
fn both_withdrawal_orders_restore_the_original_priority_and_efficiency_mode() -> Result<(), String>
{
    let (_child, process, handle) = owned_priority_process()?;
    let pass = || {
        CycleObservations::with_processes(vec![process.clone()])
            .with_foreground_source(|| None)
            .with_audio_source(|| Ok(Default::default()))
    };
    let read = || priority_and_power(&handle);
    let baseline = read()?;
    assert_eq!(
        baseline.0, NORMAL_PRIORITY_CLASS,
        "Check for an external priority policy"
    );
    let requested = PriorityClassValue::BelowNormal;
    let mut settings = background_priority_settings();
    let mut runner = RuntimeCore::default();
    for priority_first in [true, false] {
        let priority = runner.run_process_priority_update(&settings, false, &mut pass());
        assert_eq!(priority.adjusted_processes, 1, "{priority:?}");
        assert_eq!(read()?, (requested.raw(), baseline.1));

        let mut observations = pass();
        let mode = runner.run_efficiency_mode_update(&settings, false, &mut observations);
        assert_eq!(mode.throttled_processes, 1, "{mode:?}");
        let priority = runner.run_process_priority_update(&settings, false, &mut observations);
        assert_eq!(
            priority.efficiency_mode_shadowed_processes, 1,
            "{priority:?}"
        );
        let throttled = read()?;
        assert_eq!(throttled.0, PriorityClassValue::Idle.raw());
        assert!(throttled.1.execution_speed_enabled());

        // A power-source pause withdraws only the corresponding feature's claim.
        if priority_first {
            runner.run_process_priority_update(&settings, true, &mut pass());
            assert_eq!(read()?, throttled);
            runner.run_efficiency_mode_update(&settings, true, &mut pass());
        } else {
            runner.run_efficiency_mode_update(&settings, true, &mut pass());
            assert_eq!(read()?, (requested.raw(), baseline.1));
            runner.run_process_priority_update(&settings, true, &mut pass());
        }
        assert_eq!(read()?, baseline);
    }
    // A settings change schedules both domains even if both are now disabled.
    // Final readback alone cannot distinguish a stale handoff from direct restoration.
    let mut disabled = settings.clone();
    disabled.process_priority.enabled = false;
    disabled.efficiency_mode.enabled = false;
    let shared = shared_automation_state(settings.clone());
    let mut scheduler = RefreshScheduler::new(Instant::now());
    for current in [&settings, &disabled] {
        dispatch_priority_settings(&mut runner, &mut scheduler, current, &shared, &mut pass());
        if current.efficiency_mode.enabled {
            let status = shared.lock_state().status.feature_status.clone();
            assert_eq!(
                status.process_priority.efficiency_mode_shadowed_processes,
                1
            );
            assert_eq!(read()?.0, PriorityClassValue::Idle.raw());
        }
    }
    assert_eq!(read()?, baseline);
    let restorations = runner
        .action_log
        .entries()
        .into_iter()
        .filter(|entry| entry.result == super::ActionLogResult::Restored)
        .map(|entry| entry.feature)
        .collect::<Vec<_>>();
    assert_eq!(restorations, [super::ActionLogFeature::EfficiencyMode]);

    // A full Efficiency Mode disable now leaves Process Priority requesting Idle.
    // Replaying the shadowed Below Normal claim would require a second write back to Idle.
    dispatch_priority_settings(&mut runner, &mut scheduler, &settings, &shared, &mut pass());
    let seed = shared.lock_state().status.feature_status.clone();
    assert_eq!(seed.process_priority.efficiency_mode_shadowed_processes, 1);
    let throttled = read()?;
    assert_eq!(throttled.0, PriorityClassValue::Idle.raw());
    assert!(throttled.1.execution_speed_enabled());
    let mut handoff = settings.clone();
    handoff.efficiency_mode.enabled = false;
    handoff.process_priority.background_priority = PriorityClassValue::Idle.setting();
    dispatch_priority_settings(&mut runner, &mut scheduler, &handoff, &shared, &mut pass());
    let status = shared.lock_state().status.feature_status.clone();
    assert!(!status.efficiency_mode.enabled);
    assert_eq!(status.efficiency_mode.failed_processes, 0);
    assert_eq!(status.process_priority.adjusted_processes, 1);
    assert_eq!(status.process_priority.failed_processes, 0);
    assert_eq!(read()?, (PriorityClassValue::Idle.raw(), baseline.1));
    let summaries = runner.action_log.summaries();
    assert_eq!(
        summaries[&super::ActionLogFeature::EfficiencyMode].successful_actions,
        1
    );
    assert!(!summaries.contains_key(&super::ActionLogFeature::ProcessPriority));
    dispatch_priority_settings(&mut runner, &mut scheduler, &disabled, &shared, &mut pass());
    assert_eq!(read()?, baseline);

    // Both background policies can request Idle. Only Efficiency Mode owns power throttling.
    let idle = PriorityClassValue::Idle;
    settings.process_priority.background_priority = idle.setting();
    settings.process_priority.preserve_background_priority = true;
    let priority = runner.run_process_priority_update(&settings, false, &mut pass());
    assert_eq!(priority.adjusted_processes, 1, "{priority:?}");
    assert_eq!(read()?, (idle.raw(), baseline.1));
    runner.run_process_priority_update(&settings, true, &mut pass());
    assert_eq!(read()?, baseline);

    // Match the worker's dispatch order, including the handoff to a same-value claim.
    let mut observations = pass();
    runner.run_efficiency_mode_update(&settings, false, &mut observations);
    let throttled = read()?;
    assert_eq!(throttled.0, idle.raw());
    assert!(throttled.1.execution_speed_enabled());
    assert_ne!(throttled.1, baseline.1, "Expected a power state transition");
    let priority = runner.run_process_priority_update(&settings, false, &mut observations);
    assert_eq!(
        priority.efficiency_mode_shadowed_processes, 1,
        "{priority:?}"
    );
    assert_eq!(read()?, throttled);
    runner.run_efficiency_mode_update(&settings, true, &mut pass());
    assert_eq!(read()?, (idle.raw(), baseline.1));
    runner.run_process_priority_update(&settings, true, &mut pass());
    assert_eq!(read()?, baseline);
    settings.process_priority.foreground_detection_enabled = true;
    settings.process_priority.foreground_priority = PriorityClassValue::AboveNormal.setting();
    settings.process_priority.preserve_foreground_priority = false;
    settings.process_priority.background_priority = requested.setting();
    settings.process_priority.preserve_background_priority = false;
    settings
        .process_priority
        .child_protection
        .focused_app_children = false;
    settings.efficiency_mode.foreground_detection_enabled = true;
    settings.efficiency_mode.foreground_efficiency_mode = false;
    settings.efficiency_mode.visible_window_detection_enabled = true;
    settings.efficiency_mode.visible_window_efficiency_mode = true;
    settings.adaptive_engine.enabled = true;
    settings
        .efficiency_mode
        .child_protection
        .focused_app_children = false;
    let current = std::process::id();
    let mut rows = crate::foreground::list_processes_with_paths()?;
    rows.retain(|row| row.id == current || row.id == process.id);
    assert_eq!(rows.len(), 2);
    let shared = shared_automation_state(settings.clone());
    let plan = priority_plan(&settings, &runner);
    let mut scheduler = RefreshScheduler::new(Instant::now());
    for focus in [current, process.id, current, process.id] {
        super::notify_windows_event(&shared, super::WindowsAutomationEvent::ForegroundChanged);
        let events = super::automation_snapshot(&shared).unwrap().wake_events;
        let now = Instant::now();
        WakeSchedule::new(&events, &Default::default()).apply_events(
            &mut scheduler,
            now,
            &events,
            false,
            false,
        );
        if events.foreground_changed {
            plan.apply_foreground(&mut scheduler, now, &settings, &runner);
        }
        let mut observations =
            CycleObservations::with_adaptive_cpu_sample(rows.clone(), Some(focus), None)
                .with_visible_windows([process.id].into())
                .with_audio_source(|| Ok(Default::default()));
        PriorityDispatch {
            settings: &settings,
            shared: &shared,
            plan: &plan,
            now,
            focus_only: events.foreground_changed,
        }
        .before_adaptive(&mut runner, &mut scheduler, &mut observations);
        let status = shared.lock_state().status.feature_status.clone();
        let mode = &status.efficiency_mode;
        let priority = &status.process_priority;
        assert_eq!(mode.failed_processes, 0, "{mode:?}");
        assert_eq!(priority.failed_processes, 0, "{priority:?}");
        if focus == current {
            assert_eq!(priority.efficiency_mode_shadowed_processes, 1);
            assert_eq!(read()?, throttled);
        } else {
            assert_eq!(priority.adjusted_processes, 1);
            assert_eq!(read()?, (PriorityClassValue::AboveNormal.raw(), baseline.1));
        }
    }
    runner.shutdown()?;
    assert_eq!(read()?, baseline);
    Ok(())
}

#[test]
#[ignore = "changes and restores priority and Efficiency Mode on two owned Windows processes"]
fn settings_change_withdraws_one_sibling_and_hands_off_the_other() -> Result<(), String> {
    let (_first_child, mut withdrawn, first) = owned_priority_process()?;
    let (_second_child, retained, second) = owned_priority_process()?;
    let read = || Ok::<_, String>([priority_and_power(&first)?, priority_and_power(&second)?]);
    let baseline = read()?;
    assert!(baseline
        .iter()
        .all(|state| state.0 == NORMAL_PRIORITY_CLASS));

    let mut settings = background_priority_settings();
    let shared = shared_automation_state(settings.clone());
    let mut runner = RuntimeCore::default();
    let mut scheduler = RefreshScheduler::new(Instant::now());
    let mut dispatch = |settings: &Settings, row: ProcessInfo| {
        let mut observations = CycleObservations::with_processes(vec![row, retained.clone()])
            .with_foreground_source(|| None)
            .with_audio_source(|| Ok(Default::default()));
        dispatch_priority_settings(
            &mut runner,
            &mut scheduler,
            settings,
            &shared,
            &mut observations,
        );
        shared.lock_state().status.feature_status.clone()
    };
    let seed = dispatch(&settings, withdrawn.clone());
    assert_eq!(seed.process_priority.efficiency_mode_shadowed_processes, 2);
    assert_eq!(seed.efficiency_mode.throttled_processes, 2);
    for (priority, power) in read()? {
        assert_eq!(priority, PriorityClassValue::Idle.raw());
        assert!(power.execution_speed_enabled());
    }

    withdrawn.can_set_information = false;
    settings.efficiency_mode.background_efficiency_mode = false;
    settings.process_priority.background_priority = PriorityClassValue::AboveNormal.setting();
    let status = dispatch(&settings, withdrawn);
    assert_eq!(status.efficiency_mode.failed_processes, 0);
    assert_eq!(status.efficiency_mode.throttled_processes, 0);
    assert_eq!(status.process_priority.failed_processes, 0);
    assert_eq!(status.process_priority.adjusted_processes, 1);
    assert_eq!(
        read()?,
        [
            baseline[0],
            (PriorityClassValue::AboveNormal.raw(), baseline[1].1)
        ]
    );
    let priority_log = runner
        .action_log
        .entries()
        .into_iter()
        .filter(|entry| entry.feature == super::ActionLogFeature::ProcessPriority)
        .map(|entry| entry.result)
        .collect::<Vec<_>>();
    assert_eq!(priority_log, [super::ActionLogResult::Applied]);

    runner.shutdown()?;
    assert_eq!(read()?, baseline);
    Ok(())
}
