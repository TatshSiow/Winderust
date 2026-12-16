use super::*;
use crate::{
    action_log::MUTATION_RECOVERY_BLOCKED, config::MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
    control::priority_efficiency::PriorityEfficiencyReleaseFailure,
};

#[test]
fn release_log_coalesces_the_recovery_block_and_keeps_primary_failures() {
    let blocked = ProcessControlError::Recovery(MUTATION_RECOVERY_BLOCKED.to_owned());
    let failures = [
        (42, "Process Priority", blocked.clone()),
        (43, "Power Throttling", blocked),
        (
            43,
            "Power Throttling",
            ProcessControlError::AccessDenied("Access is denied.".to_owned()),
        ),
    ]
    .into_iter()
    .map(
        |(process_id, property, error)| PriorityEfficiencyReleaseFailure {
            process_id,
            process_name: "app.exe".to_owned(),
            executable_path: r"C:\Apps\app.exe".to_owned(),
            property,
            error,
        },
    )
    .collect();
    let mut log = ActionLog::default();
    EfficiencyModeManager::record_release_summary(
        PriorityEfficiencyReleaseSummary {
            restored_processes: 0,
            failures,
        },
        &mut log,
        "efficiency_mode.release_reason_feature_disabled",
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].reason, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(entries[0].process_id, Some(42));
    assert_eq!(
        entries[1].reason,
        "Restore Power Throttling failed. Access is denied."
    );
    assert_eq!(
        log.summaries()[&ActionLogFeature::EfficiencyMode].failed_actions,
        3
    );
}

#[test]
fn efficiency_mode_skips_audio_when_disabled_idle_or_suppressed() {
    let update = |automation_enabled, enabled, processes, manager: &mut EfficiencyModeManager| {
        let mut observations = CycleObservations::with_processes(processes)
            .with_audio_source(|| panic!("a pass without claims must not read audio"));
        manager.update(
            &mut PriorityEfficiencyController::default(),
            &EfficiencyModeSettings {
                enabled,
                foreground_detection_enabled: false,
                ..Default::default()
            },
            &ProcessGuardSettings::default(),
            automation_enabled,
            true,
            None,
            &mut observations,
            &mut ActionLog::default(),
        )
    };
    let mut manager = EfficiencyModeManager::default();
    for (automation_enabled, enabled) in [(false, true), (true, false), (true, true)] {
        let snapshot = update(automation_enabled, enabled, Vec::new(), &mut manager);
        assert_eq!(snapshot.enabled, automation_enabled && enabled);
        assert!(!snapshot.observation_paused);
        assert_eq!(snapshot.scanned_processes, 0);
    }

    let path = r"C:\Apps\synthetic.exe";
    for _ in 0..MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD {
        manager.record_process_failure(path);
    }
    let snapshot = update(
        true,
        true,
        vec![crate::foreground::ProcessInfo {
            id: u32::MAX,
            name: "synthetic.exe".to_owned(),
            image_path: Some(path.into()),
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
        }],
        &mut manager,
    );
    assert_eq!(snapshot.skipped_processes, 1);
}

#[test]
fn unverified_focused_executable_pauses_only_with_focus_detection() {
    let mut manager = EfficiencyModeManager::default();
    let mut controller = PriorityEfficiencyController::default();
    let mut observations = CycleObservations::with_processes(Vec::new());
    let mut action_log = ActionLog::default();
    let mut settings = EfficiencyModeSettings {
        enabled: true,
        foreground_detection_enabled: true,
        ..Default::default()
    };
    let mut update = |settings: &EfficiencyModeSettings| {
        manager.update(
            &mut controller,
            settings,
            &ProcessGuardSettings::default(),
            true,
            true,
            Some(std::process::id()),
            &mut observations,
            &mut action_log,
        )
    };

    assert!(update(&settings).observation_paused);
    settings.foreground_detection_enabled = false;
    assert!(!update(&settings).observation_paused);
}

#[test]
fn process_failure_message_includes_action_name_pid_and_error() {
    assert_eq!(
        process_failure_message("Restore", 42, "browser.exe", "OpenProcess failed."),
        "Restore browser.exe (42): OpenProcess failed."
    );
}

#[test]
fn repeated_failures_suppress_future_efficiency_attempts_once() {
    let mut manager = EfficiencyModeManager::default();
    let mut log = ActionLog::new(8);
    let executable_path = r"C:\Apps\app.exe";

    manager.record_process_failure(executable_path);
    manager.record_process_failure(executable_path);
    assert!(
        !manager
            .check_process_suppression(42, "app.exe", executable_path, &mut log)
            .suppressed
    );
    assert!(log.entries().is_empty());

    manager.record_process_failure(executable_path);
    assert!(
        manager
            .check_process_suppression(42, "app.exe", executable_path, &mut log)
            .suppressed
    );
    assert!(manager.is_process_suppressed(43, r"C:/Apps/app.exe", &mut log));

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_name, "app.exe");
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
}

#[test]
fn first_suppression_reports_once() {
    let mut manager = EfficiencyModeManager::default();
    let mut log = ActionLog::new(8);

    manager.record_process_failure("app.exe");
    manager.record_process_failure("app.exe");
    manager.record_process_failure("app.exe");

    let first = manager.check_process_suppression(42, "app.exe", "app.exe", &mut log);
    let second = manager.check_process_suppression(42, "app.exe", "app.exe", &mut log);

    assert!(first.suppressed);
    assert!(first.newly_suppressed);
    assert!(second.suppressed);
    assert!(!second.newly_suppressed);
}
