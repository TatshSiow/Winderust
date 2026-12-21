use super::*;
use crate::config::{ProcessIoPrioritySetting, ResourceThresholdsRule};
use std::sync::{mpsc::TryRecvError, Barrier};

#[test]
fn active_passes_order_observations_and_drain_commands_under_concurrent_shutdown() {
    for thresholds in [false, true] {
        check_active_shutdown(thresholds, Ok(()));
        check_active_shutdown(thresholds, Err("injected worker exit failure".into()));
    }
}

fn check_active_shutdown(thresholds: bool, terminal: Result<(), String>) {
    let runtime = idle_runtime();
    {
        let mut state = runtime.shared.lock_state();
        state.tray_power = None;
        let settings = Arc::make_mut(&mut state.settings);
        settings.general.enabled = true;
        settings.general.windows_notifications = false;
        settings.adaptive_engine.enabled = true;
        assert!(!adaptive_engine_process_required(settings));
        assert!(!adaptive_power_plan_required(settings));

        // Exercise both priority scans on the same live catalog without requesting writes.
        let process = &mut settings.process_priority;
        process.enabled = true;
        process.foreground_detection_enabled = false;
        process.foreground_priority = ProcessPrioritySetting::Default;
        process.visible_window_priority = ProcessPrioritySetting::Default;
        process.background_priority = ProcessPrioritySetting::Default;
        let io = &mut settings.io_priority;
        io.enabled = true;
        io.foreground_detection_enabled = false;
        io.foreground_priority = ProcessIoPrioritySetting::Default;
        io.visible_window_priority = ProcessIoPrioritySetting::Default;
        io.background_priority = ProcessIoPrioritySetting::Default;
        settings.resource_thresholds.enabled = thresholds;
        settings
            .resource_thresholds
            .rules
            .push(ResourceThresholdsRule::new(
                r"C:\Winderust\no-l1-target.exe".into(),
            ));
    }
    let timeout = Duration::from_secs(10);
    let (sample, sampled) = sync_channel(1);
    let (advance, resume) = sync_channel(1);
    let (result, first) = sync_channel(1);
    let command = ProcessControlCommand::DynamicPriorityBoost {
        targets: Vec::new(),
        state: DynamicPriorityBoostState::Enabled,
        result,
    };
    let expected = terminal.clone();
    runtime
        .sync_worker_with_spawn(Some(command), |shared| {
            thread::Builder::new().spawn(move || {
                run_background_automation(
                    shared,
                    || Some(true),
                    || false,
                    |runner| {
                        sample.send(thread::current().id()).unwrap();
                        resume.recv_timeout(timeout).unwrap();
                        runner.run_bottleneck_classifier_update()
                    },
                )?;
                terminal
            })
        })
        .unwrap();

    let owner = sampled.recv_timeout(timeout).unwrap();
    let status = || Arc::clone(&runtime.shared.lock_state().status.feature_status);
    let before = status();
    assert!(before.process_priority.scanned_processes > 0);
    assert_eq!(before.process_priority.adjusted_processes, 0);
    assert!(!before.io_priority.enabled);
    assert!(!before.resource_thresholds.observation_known);
    assert!(matches!(first.try_recv(), Err(TryRecvError::Empty)));

    // A visibility edge makes the next sample due without waiting for a periodic tick.
    let submit = || {
        runtime
            .request_dynamic_priority_boost_action(Vec::new(), DynamicPriorityBoostState::Enabled)
    };
    notify_tray_visibility_changed(&runtime.shared, false);
    let taken = submit().unwrap();
    advance.send(()).unwrap();
    assert_eq!(sampled.recv_timeout(timeout).unwrap(), owner);
    assert!(first.try_recv().unwrap().unwrap().results.is_empty());
    let after = status();
    assert!(after.bottleneck_classifier.enabled);
    assert_eq!(
        after.io_priority.scanned_processes,
        before.process_priority.scanned_processes
    );
    assert_eq!(after.io_priority.adjusted_processes, 0);
    assert_eq!(after.resource_thresholds.observation_known, thresholds);
    assert!(runtime
        .shared
        .lock_state()
        .process_control_commands
        .is_empty());

    // One command belongs to the paused pass. The other must drain at intake closure.
    let queued = submit().unwrap();
    let start = Barrier::new(3);
    let shutdown = || {
        start.wait();
        runtime.shutdown()
    };
    thread::scope(|scope| {
        let exit = scope.spawn(shutdown);
        let fallback = scope.spawn(shutdown);
        start.wait();
        assert_eq!(
            queued.recv_timeout(timeout).unwrap().unwrap_err(),
            RuntimeCommandError::RuntimeStopped
        );
        assert_eq!(submit().unwrap_err(), RuntimeCommandError::RuntimeStopped);
        assert!(matches!(taken.try_recv(), Err(TryRecvError::Empty)));
        assert!(runtime.shared.lock_state().idle_action_log.is_none());
        assert!(!exit.is_finished() && !fallback.is_finished());
        advance.send(()).unwrap();
        assert_eq!(
            taken.recv_timeout(timeout).unwrap().unwrap_err(),
            RuntimeCommandError::RuntimeStopped
        );
        let result = exit.join().unwrap();
        assert_eq!(fallback.join().unwrap(), result);
        assert_eq!(runtime.shutdown(), result);
        match expected {
            Ok(()) => result.unwrap(),
            Err(message) => assert!(result.unwrap_err().contains(&message)),
        }
    });
    for reply in [first, taken, queued] {
        assert!(matches!(reply.try_recv(), Err(TryRecvError::Disconnected)));
    }
    assert!(matches!(
        sampled.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
    let state = runtime.shared.lock_state();
    assert!(state.stop_requested && !state.worker_accepting_work);
    assert!(state.process_control_commands.is_empty());
    assert!(state.idle_action_log.is_some());
}
