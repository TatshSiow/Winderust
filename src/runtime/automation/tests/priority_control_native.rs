use super::{CycleObservations, RuntimeCore, Settings};
use crate::{
    control::{
        priority_efficiency::{
            PriorityClassValue, PriorityEfficiencyPlatform, WindowsPriorityEfficiencyPlatform,
        },
        process::open_process_for_property_query,
    },
    foreground::{
        capture_process_action_target, process_list::observe_policy_process_metadata, ProcessInfo,
    },
};
use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, NORMAL_PRIORITY_CLASS};

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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

#[test]
#[ignore = "changes and restores priority and Efficiency Mode on an owned Windows process"]
fn both_withdrawal_orders_restore_the_original_priority_and_efficiency_mode() -> Result<(), String>
{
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
    let pass = || {
        CycleObservations::with_processes(vec![process.clone()])
            .with_foreground_source(|| None)
            .with_audio_source(|| Ok(Default::default()))
    };
    // Efficiency Mode's display flag alone cannot show whether the original
    // power mask was restored once the priority is no longer Idle.
    let handle = open_process_for_property_query(&target, false).map_err(|e| e.to_string())?;
    let read = || -> Result<_, String> {
        let mut platform = WindowsPriorityEfficiencyPlatform;
        Ok((
            platform
                .query_priority(&handle)
                .map_err(|e| e.to_string())?,
            platform.query_power(&handle).map_err(|e| e.to_string())?,
        ))
    };
    let baseline = read()?;
    assert_eq!(
        baseline.0, NORMAL_PRIORITY_CLASS,
        "Check for an external priority policy"
    );
    let requested = PriorityClassValue::BelowNormal;
    let mut settings = Settings::default();
    settings.general.allow_cross_session_process_control = false;
    settings.process_priority.enabled = true;
    settings.process_priority.foreground_detection_enabled = false;
    settings.process_priority.visible_window_detection_enabled = false;
    settings.process_priority.background_priority = requested.setting();
    settings.process_priority.preserve_background_priority = false;
    settings.efficiency_mode.enabled = true;
    settings.efficiency_mode.foreground_detection_enabled = false;
    settings.efficiency_mode.visible_window_detection_enabled = false;
    settings.efficiency_mode.background_efficiency_mode = true;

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
    settings
        .efficiency_mode
        .child_protection
        .focused_app_children = false;
    let current = std::process::id();
    let mut rows = crate::foreground::list_processes_with_paths()?;
    rows.retain(|row| row.id == current || row.id == target.id);
    assert_eq!(rows.len(), 2);
    for focus in [current, target.id, current, target.id] {
        let mut observations =
            CycleObservations::with_adaptive_cpu_sample(rows.clone(), Some(focus), None)
                .with_audio_source(|| Ok(Default::default()));
        let (mode, priority) =
            runner.run_priority_and_efficiency_update(&settings, &mut observations);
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
