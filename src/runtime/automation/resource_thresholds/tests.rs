use super::*;
use crate::{
    config::{ResourceThresholdsAction, ResourceThresholdsRule, ResourceThresholdsSelector},
    features::watchdog::resource_thresholds::tests::{process, settings, tick},
    process_values::ProcessInfo,
};
use std::time::Duration;

#[test]
fn inactive_and_invalid_rules_skip_the_catalog_and_failed_reads_interrupt_qualification() {
    use crate::runtime::observations::ObservationSources;

    let mut manager = ResourceThresholdsManager::default();
    let guard = ProcessGuardSettings::default();
    let mut configured = settings();
    let mut unused = CycleObservations::with_sources(ObservationSources {
        process_entries: || panic!("no active valid rule"),
        ..Default::default()
    });
    let (status, events) = manager.update(&configured, &guard, false, &mut unused);
    assert_eq!(status, ResourceThresholdsSnapshot::default());
    assert!(events.is_empty());
    configured.sustained_seconds = 0;
    let (status, events) = manager.update(&configured, &guard, true, &mut unused);
    assert!(status.last_error.is_some() && events.is_empty());

    let configured = settings();
    let row = process();
    let start = Instant::now();
    let observe = |manager: &mut ResourceThresholdsManager, second| {
        tick(
            &mut manager.policy,
            &configured,
            &row,
            start,
            second,
            Some(950),
        )
    };
    assert!(observe(&mut manager, 0).is_empty());
    assert!(observe(&mut manager, 1).is_empty());
    let mut failed = CycleObservations::with_sources(ObservationSources {
        process_entries: || Err("catalog unavailable".into()),
        ..Default::default()
    });
    let (status, events) = manager.update(&configured, &guard, true, &mut failed);
    assert_eq!(status.last_error.as_deref(), Some("catalog unavailable"));
    assert!(!status.observation_known && events.is_empty());
    assert!(observe(&mut manager, 2).is_empty());
    assert!(observe(&mut manager, 3).is_empty());
    assert_eq!(observe(&mut manager, 4).len(), 1);
}

#[test]
fn opaque_prior_pid_keeps_the_incident_until_its_generation_is_known() {
    let mut settings = settings();
    settings.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut manager = ResourceThresholdsManager::default();
    let mut process = process();
    let start = Instant::now();
    for second in 0..=2 {
        let events = tick(
            &mut manager.policy,
            &settings,
            &process,
            start,
            second,
            Some(950),
        );
        assert_eq!(events.len(), usize::from(second == 2));
    }

    let path_only = ProcessInfo {
        creation_time: None,
        ..process.clone()
    };
    let opaque = ProcessInfo {
        image_path: None,
        is_critical: None,
        ..path_only.clone()
    };
    let guard = crate::config::ProcessGuardSettings::default();
    for unresolved in [opaque.clone(), path_only] {
        let (snapshot, events) = manager.update(
            &settings,
            &guard,
            true,
            &mut CycleObservations::with_processes(vec![unresolved]),
        );
        assert!(events.is_empty());
        assert_eq!(snapshot.monitored_processes, 0);
        assert_eq!(snapshot.skipped_processes, 1);
    }

    for second in 5..=7 {
        assert!(tick(
            &mut manager.policy,
            &settings,
            &process,
            start,
            second,
            Some(950)
        )
        .is_empty());
    }

    process.creation_time = Some(20);
    let reused = ProcessInfo {
        creation_time: process.creation_time,
        ..opaque
    };
    let (snapshot, events) = manager.update(
        &settings,
        &guard,
        true,
        &mut CycleObservations::with_processes(vec![reused]),
    );
    assert!(events.is_empty());
    assert_eq!(snapshot.skipped_processes, 0);

    for second in 8..=10 {
        let events = tick(
            &mut manager.policy,
            &settings,
            &process,
            start,
            second,
            Some(950),
        );
        assert_eq!(events.len(), usize::from(second == 10));
        if let [event] = events.as_slice() {
            assert_eq!(event.targets.len(), 1);
            assert_eq!(event.targets[0].creation_time, 20);
        }
    }
}

#[test]
fn live_memory_rule_terminates_only_its_owned_disposable_children() {
    use std::{
        os::windows::process::CommandExt,
        process::{Child, Command, Stdio},
    };
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // Retained stdin keeps these private children alive; no other cmd instance is evaluated.
    let mut children: Vec<_> = (0..2)
        .map(|_| {
            ChildGuard(
                Command::new("cmd.exe")
                    .args(["/d", "/q", "/c", "set /p resource_thresholds_wait="])
                    .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    let processes: Vec<_> = CycleObservations::default()
        .processes_with_paths()
        .unwrap()
        .iter()
        .filter(|process| children.iter().any(|child| process.id == child.0.id()))
        .cloned()
        .collect();
    assert_eq!(processes.len(), 2);
    let process = &processes[0];
    let mut rule = ResourceThresholdsRule::new(
        process
            .image_path
            .as_ref()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    );
    rule.cpu.enabled = false;
    rule.memory.enabled = true;
    rule.memory_unit = crate::config::ResourceThresholdsMemoryUnit::Megabytes;
    rule.memory.warning.threshold = 1;
    rule.memory.critical.threshold = 2;
    rule.memory.critical.action = ResourceThresholdsAction::Terminate;
    let settings = ResourceThresholdsSettings {
        enabled: true,
        sustained_seconds: 1,
        notify: false,
        rules: vec![rule],
    };
    // Use real reads and identity checks, scoped to just the two owned generations.
    let mut manager = ResourceThresholdsManager::default();
    let mut observe = || {
        manager.update(
            &settings,
            &Default::default(),
            true,
            &mut CycleObservations::with_processes(processes.clone()),
        )
    };
    assert!(observe().1.is_empty());
    std::thread::sleep(Duration::from_millis(1100));
    let (_, events) = observe();
    assert_eq!(events.len(), 1);
    let event = events.into_iter().next().unwrap();
    assert!(event.critical);
    assert!(!event.notify);
    assert_eq!(event.response.action, ResourceThresholdsAction::Terminate);
    assert_eq!(event.targets.len(), 2);
    assert!(event
        .targets
        .iter()
        .all(|target| children.iter().any(|child| target.id == child.0.id())));
    crate::control::process_termination::ProcessTerminationController::default()
        .terminate_batch(event.targets, false, &Default::default())
        .into_termination_result()
        .unwrap();
    for child in &mut children {
        assert!(!child.0.wait().unwrap().success());
    }
}
