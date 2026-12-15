use super::*;
use crate::runtime::{
    automation::WindowsEventWatcherChange,
    scheduler::{RefreshDomain::*, ALL_REFRESH_DOMAINS},
};
use std::{sync::mpsc::sync_channel, time::Duration};

fn assert_due(scheduler: &RefreshScheduler, now: Instant, expected: &[RefreshDomain]) {
    for domain in ALL_REFRESH_DOMAINS {
        assert_eq!(
            scheduler.is_due(domain, now),
            expected.contains(&domain),
            "{domain:?} for {expected:?}"
        );
    }
}

#[test]
fn command_wakes_preserve_queue_order_and_use_their_dispatch_time() {
    use ProcessControlCommand as Command;
    let events = AutomationWakeEvents::default();
    let mut commands = VecDeque::from([
        Command::ProcessMemoryTrim {
            targets: Vec::new(),
            result: sync_channel(1).0,
        },
        Command::KeepRunningResume {
            executable_path: "watch.exe".into(),
        },
        Command::AppSuspensionPathAction {
            executable_path: "hold.exe".into(),
            freeze: false,
            result: sync_channel(1).0,
        },
    ]);
    let event_time = Instant::now();
    let dispatch_time = event_time + Duration::from_millis(30);
    let mut scheduler = RefreshScheduler::new(dispatch_time + Duration::from_secs(1));
    let wake = WakeSchedule::new(&events, &commands);
    assert!(
        !wake.memory_trim_requested,
        "Process List trim has its own targets"
    );
    assert!(wake.app_suspension_requested);
    wake.apply_events(&mut scheduler, event_time, &events, false, false);
    assert_due(&scheduler, event_time, &[KeepRunning]);
    wake.apply_commands(&mut scheduler, dispatch_time);
    assert_due(&scheduler, event_time, &[KeepRunning]);
    assert_due(&scheduler, dispatch_time, &[KeepRunning, AppSuspension]);

    commands.pop_front();
    commands.pop_back();
    commands.push_back(Command::MemoryTrim {
        result: sync_channel(1).0,
    });
    commands.push_back(Command::AppSuspension {
        targets: Vec::new(),
        suspend: true,
        result: sync_channel(1).0,
    });
    let wake = WakeSchedule::new(&events, &commands);
    assert!(
        wake.keep_running_requested && wake.memory_trim_requested && wake.app_suspension_requested
    );
    assert!(matches!(commands[0], Command::KeepRunningResume { .. }));
    assert!(matches!(commands[1], Command::MemoryTrim { .. }));
    assert!(matches!(commands[2], Command::AppSuspension { .. }));
    wake.apply_commands(&mut scheduler, dispatch_time);
    assert_due(
        &scheduler,
        dispatch_time,
        &[KeepRunning, AppSuspension, MemoryTrim],
    );
}

#[test]
fn watcher_transitions_and_resume_refresh_only_affected_domains() {
    let now = Instant::now();
    let later = now + Duration::from_secs(10);
    for change in [
        WindowsEventWatcherChange::Lost,
        WindowsEventWatcherChange::Started,
    ] {
        let events = AutomationWakeEvents {
            windows_event_watcher_change: Some(change),
            ..Default::default()
        };
        let wake = WakeSchedule::new(&events, &VecDeque::new());
        let mut scheduler = RefreshScheduler::new(later);
        scheduler.wait_for_event(TimerResolution);
        assert!(wake.instance_context_changed);
        wake.apply_events(&mut scheduler, now, &events, false, false);
        assert_due(
            &scheduler,
            now,
            &[
                PowerPlanCheck,
                SleepPrevention,
                TimerResolution,
                KeepRunning,
                InstanceLimits,
                InstanceBalancing,
            ],
        );
    }
    let events = AutomationWakeEvents {
        suspend_resume: true,
        power_changed: true,
        ..Default::default()
    };
    let mut scheduler = RefreshScheduler::new(later);
    let wake = WakeSchedule::new(&events, &VecDeque::new());
    wake.apply_events(&mut scheduler, now, &events, false, false);
    assert_due(
        &scheduler,
        now,
        &[
            PowerPlanCheck,
            TimerResolution,
            KeepRunning,
            InstanceLimits,
            InstanceBalancing,
        ],
    );
}

#[test]
fn settings_cover_all_domains_and_rule_resets_stay_local() {
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now + Duration::from_secs(10));
    let events = AutomationWakeEvents {
        input_activity: true,
        app_switch: true,
        ..Default::default()
    };
    let wake = WakeSchedule::new(&events, &VecDeque::new());
    assert!(!wake.instance_context_changed);
    wake.apply_events(&mut scheduler, now, &events, false, true);
    // Input and app-switch handling remain ordered with the worker's native reads.
    assert_due(&scheduler, now, &[InstanceBalancing]);

    let events = AutomationWakeEvents {
        foreground_changed: true,
        window_created: true,
        session_changed: true,
        clock_changed: true,
        ..Default::default()
    };
    let wake = WakeSchedule::new(&events, &VecDeque::new());
    assert!(wake.instance_context_changed);
    wake.apply_events(&mut scheduler, now, &events, false, false);
    assert!(scheduler.is_due(ProcessAppearance, now));
    assert!(scheduler.is_due(ProcessPriority, now));
    assert!(scheduler.is_due(KeepRunning, now));
    assert!(!scheduler.is_due(CpuAllocationReconciliation, now));
    wake.apply_events(&mut scheduler, now, &events, true, true);
    assert_due(&scheduler, now, &ALL_REFRESH_DOMAINS);
}
