use super::*;
use crate::action_log::ActionLogEntry;
use crate::{config::ProcessGpuPrioritySetting, foreground::ProcessInfo};

#[test]
fn unverified_foreground_pauses_when_policy_depends_on_focus() {
    let process_id = std::process::id();
    let mut observations = CycleObservations::with_processes(vec![ProcessInfo {
        id: process_id,
        creation_time: Some(0),
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: "test process".to_owned(),
        image_path: None,
    }]);
    let mut manager = GpuPriorityManager::default();
    let mut controller = GpuPriorityController::default();
    let mut action_log = ActionLog::default();
    let mut settings = GpuPrioritySettings {
        enabled: true,
        foreground_priority: ProcessGpuPrioritySetting::Idle,
        background_priority: ProcessGpuPrioritySetting::Default,
        ..Default::default()
    };
    let mut update = |settings: &GpuPrioritySettings| {
        manager.update(
            &mut controller,
            settings,
            &ProcessGuardSettings::default(),
            true,
            true,
            Some(process_id),
            &mut observations,
            &mut action_log,
        )
    };

    assert!(update(&settings).observation_paused);
    settings.foreground_detection_enabled = false;
    assert!(!update(&settings).observation_paused);

    settings.foreground_detection_enabled = true;
    settings.foreground_priority = ProcessGpuPrioritySetting::Default;
    settings.child_protection.focused_app_children = false;
    let uniform = update(&settings);
    assert!(!uniform.observation_paused);
    assert_eq!(uniform.scanned_processes, 1);
}

#[test]
fn repeated_failures_emit_one_gpu_auto_exclusion_and_success_resets_it() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\Apps\app.exe";
    let mut observations = crate::features::priority_control::sibling_processes();
    let settings = GpuPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_priority: ProcessGpuPrioritySetting::Idle,
        ..Default::default()
    };
    let mut controller = GpuPriorityController::default();
    manager.failure_suppression.record_process_failure(path);
    manager
        .failure_suppression
        .record_process_failure(r"C:/Apps/app.exe");
    assert!(
        !manager
            .failure_suppression
            .process_suppression(path)
            .suppressed
    );
    manager.failure_suppression.record_process_failure(path);
    for expected in [vec![path.to_owned()], Vec::new()] {
        let status = manager.update(
            &mut controller,
            &settings,
            &ProcessGuardSettings::default(),
            true,
            true,
            None,
            &mut observations,
            &mut log,
        );
        assert_eq!(status.skipped_processes, 2);
        assert_eq!(status.auto_excluded_processes, expected);
        assert_eq!(status.failed_processes, 0);
        assert_eq!(status.adjusted_processes, 0);
    }
    assert_eq!(log.entries().len(), 1);
    assert_eq!(log.entries()[0].feature, ActionLogFeature::GpuPriority);
    manager.failure_suppression.clear_process_failure(path);
    assert!(
        !manager
            .failure_suppression
            .process_suppression(path)
            .suppressed
    );
}

#[test]
fn gpu_context_pending_state_is_independent_for_sibling_processes() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    let path = r"C:\Apps\app.exe";
    let ready = (42, 100);
    let waiting = (43, 101);
    let missing = Err(ProcessControlError::Unavailable(
        "GPU context unavailable".to_owned(),
    ));
    let unchanged = Ok(GpuPriorityApplyOutcome::Unchanged);

    // A ready process and a waiting process can share one executable.
    // The ready result used to clear the waiting process's pending state.
    manager.observe_skip_result(ready, path, &unchanged, &log);
    manager.observe_skip_result(waiting, path, &missing, &log);
    manager.record_pending_log_summaries(0, now, &mut log);
    manager.observe_skip_result(ready, path, &unchanged, &log);
    manager.observe_skip_result(waiting, path, &missing, &log);
    assert!(manager.warning_log.pending.is_empty());
    manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL, &mut log);

    assert_eq!(
        manager.pending_skips,
        BTreeMap::from([(waiting, GpuPrioritySkip::Unavailable)])
    );
    assert_eq!(log.entries().len(), 1);
    assert!(manager.failure_suppression.is_empty());

    // If both siblings wait, each is its own pending instance.
    manager.observe_skip_result(ready, path, &missing, &log);
    assert_eq!(manager.pending_skips.len(), 2);
    manager.observe_skip_result(waiting, path, &unchanged, &log);
    assert_eq!(
        manager.pending_skips,
        BTreeMap::from([(ready, GpuPrioritySkip::Unavailable)])
    );
}

#[test]
fn gpu_summary_counts_each_instance_once_through_reentry_and_pid_reuse() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    let first = (42, 100);
    let replacement = (42, 200);
    let denied = (43, 110);
    let path = r"C:\Apps\app.exe";
    let denied_path = r"C:\Apps\restricted.exe";
    let missing = Err(ProcessControlError::Unavailable(
        "GPU context unavailable".to_owned(),
    ));
    let identity_unavailable = Err(ProcessControlError::IdentityUnavailable(
        "GetProcessTimes(42) failed with error 5.".to_owned(),
    ));
    let access_denied = Err(ProcessControlError::AccessDenied(
        "Windows denied access".to_owned(),
    ));

    manager.observe_skip_result((1, 50), path, &missing, &log);
    manager.record_pending_log_summaries(1, now, &mut log);
    assert_eq!(log.entries().len(), 2);
    manager.observe_skip_result(first, path, &missing, &log);
    manager.observe_skip_result(first, path, &Ok(GpuPriorityApplyOutcome::Unchanged), &log);
    manager.observe_skip_result(first, path, &missing, &log);
    manager.observe_skip_result(first, path, &Err(ProcessControlError::ProcessExited), &log);
    manager.observe_skip_result(replacement, path, &identity_unavailable, &log);
    manager.observe_skip_result(
        replacement,
        path,
        &Ok(GpuPriorityApplyOutcome::Applied),
        &log,
    );
    manager.observe_skip_result(denied, denied_path, &missing, &log);
    manager.observe_skip_result(denied, denied_path, &access_denied, &log);
    manager.observe_skip_result(denied, denied_path, &missing, &log);
    manager.record_pending_log_summaries(2, now + Duration::from_secs(1), &mut log);
    assert_eq!(log.entries().len(), 2);
    manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL, &mut log);

    let entries = log.entries();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[1].process_id, Some(1));
    assert_eq!(entries[1].process_name, "app.exe");
    assert!(entries[1]
        .reason
        .starts_with("GPU priority was unavailable for 1 process. GPU context unavailable"));
    assert_eq!(entries[2].reason, "GPU priority updated for 2 processes.");
    let group = &entries[3];
    assert_eq!(group.process_id, None);
    assert!(group.process_name.is_empty());
    assert!(group.reason.starts_with(
        "Skipped GPU priority for 3 processes. GPU priority was unavailable for 2 processes, and access was denied for 1 process."
    ));
    assert_eq!(group.reason.matches("app.exe (PID 42,").count(), 2);
    assert_eq!(group.reason.matches("GPU context unavailable").count(), 1);
    assert!(group
        .reason
        .contains("GetProcessTimes(42) failed with error 5."));
    assert!(group.reason.contains("restricted.exe (PID 43,"));
    assert!(group.reason.contains("Windows denied access"));
    assert!(!group.reason.contains(r"C:\Apps"));
    assert!(manager.warning_log.pending.is_empty());
}

#[test]
fn gpu_denial_logging_preserves_path_suppression_and_tracks_exact_instances() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\Apps\restricted.exe";
    let denied = (42, 100);
    let sibling = (43, 101);
    let error = Err(ProcessControlError::AccessDenied(
        "Processes in another Windows session cannot be modified.".to_owned(),
    ));

    manager.observe_skip_result(denied, path, &error, &log);
    manager.record_pending_log_summaries(0, Instant::now(), &mut log);
    let entries = log.entries();
    assert_eq!(entries[0].process_id, Some(42));
    assert_eq!(entries[0].process_name, "restricted.exe");
    assert!(entries[0].reason.starts_with(
        "Skipped GPU priority for 1 process because access was denied. Processes in another Windows session cannot be modified."
    ));

    // A successful sibling can clear the executable's suppression. A new
    // denial from the same still-denied instance must not start another log.
    manager.failure_suppression.clear_process_failure(path);
    manager.observe_skip_result(denied, path, &error, &log);
    assert!(manager.warning_log.pending.is_empty());
    // A distinct observed denial is still counted even when the path
    // already has a failure tracker entry.
    manager.observe_skip_result(sibling, path, &error, &log);
    assert!(
        manager
            .failure_suppression
            .process_suppression(path)
            .suppressed
    );
    assert_eq!(manager.warning_log.pending.len(), 1);
    assert_eq!(
        manager.warning_log.pending[&sibling].kind,
        GpuPrioritySkip::AccessDenied
    );
}

#[test]
fn gpu_observation_pause_preserves_the_skip_summary_window() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let mut controller = GpuPriorityController::default();
    let now = Instant::now();
    let path = r"C:\Apps\app.exe";
    let missing = Err(ProcessControlError::Unavailable(
        "GPU context unavailable".to_owned(),
    ));
    let waiting = (42, 100);

    manager.observe_skip_result((1, 50), path, &missing, &log);
    manager.record_pending_log_summaries(0, now, &mut log);
    manager.observe_skip_result(waiting, path, &missing, &log);
    manager.paused_snapshot(
        &mut controller,
        &mut log,
        "temporary observation pause",
        None,
    );
    manager.observe_skip_result(waiting, path, &missing, &log);
    manager.record_pending_log_summaries(0, now + Duration::from_secs(1), &mut log);

    assert_eq!(log.entries().len(), 1);
    assert_eq!(manager.warning_log.pending.len(), 1);
}

pub(crate) fn gpu_skip_entries() -> Vec<ActionLogEntry> {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let now = Instant::now();
    let path = r"C:\private\編輯,工具.exe";
    let missing = Err(ProcessControlError::Unavailable(
        "GPU priority query returned NTSTATUS 0xC000000D.".to_owned(),
    ));
    let created = 116_444_736_000_000_001;
    manager.observe_skip_result((42, created), path, &missing, &log);
    manager.record_pending_log_summaries(0, now, &mut log);
    manager.observe_skip_result((42, created), path, &missing, &log);
    manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL, &mut log);
    manager.observe_skip_result((42, created + 1), path, &missing, &log);
    manager.record_pending_log_summaries(0, now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL * 2, &mut log);
    log.entries()
}

#[test]
fn gpu_restore_skip_keeps_the_cause_and_quiet_retries_stay_quiet() {
    use crate::control::gpu_priority::GpuPriorityReleaseFailure;

    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let cause = "GPU priority set returned NTSTATUS 0xC000000D.";
    for report in [true, false] {
        let summary = GpuPriorityReleaseSummary {
            restored_processes: 0,
            failures: vec![GpuPriorityReleaseFailure {
                process_id: 42,
                process_name: "worker.exe".into(),
                executable_path: r"C:\private\worker.exe".into(),
                error: ProcessControlError::Unavailable(cause.into()),
            }],
        };
        let reason = if report {
            "automation disabled"
        } else {
            "retry"
        };
        let failures = manager.record_release_summary(summary, &mut log, reason, report);
        assert_eq!(failures.count, 0);
    }
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_id, Some(42));
    assert_eq!(entries[0].process_name, "worker.exe");
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
    assert_eq!(
        entries[0].reason,
        format!("Skipped GPU priority restoration (automation disabled). {cause}")
    );
}

#[test]
fn gpu_skip_burst_keeps_exact_totals_and_caps_process_details() {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\private\worker.exe";
    let missing = Err(ProcessControlError::Unavailable(
        "GPU priority query returned NTSTATUS 0xC000000D.".to_owned(),
    ));
    for pid in 1..=61 {
        manager.observe_skip_result((pid, 100), path, &missing, &log);
    }
    let denied = Err(ProcessControlError::AccessDenied(
        "Windows denied access.".into(),
    ));
    manager.observe_skip_result((1, 100), path, &denied, &log);
    manager.observe_skip_result((61, 100), path, &denied, &log);
    manager.record_pending_log_summaries(0, Instant::now(), &mut log);
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    let reason = &entries[0].reason;
    assert!(reason.contains(
        "GPU priority was unavailable for 59 processes, and access was denied for 2 processes."
    ));
    assert_eq!(
        reason.matches("worker.exe (PID ").count(),
        skip_log::MAX_SKIP_DETAILS
    );
    assert!(reason.contains("Windows denied access."));
    assert!(reason.ends_with("Details omitted for 29 processes."));
    assert!(!reason.contains("private"));
    assert!(manager.warning_log.pending.is_empty());
}

pub(crate) fn gpu_restriction_entries() -> Vec<ActionLogEntry> {
    let mut manager = GpuPriorityManager::default();
    let mut log = ActionLog::new(8);
    let path = r"C:\private\worker.exe";
    let cause = "GPU priority query returned NTSTATUS 0xC000000D.";
    let restricted = Ok(GpuPriorityApplyOutcome::Win32kRestricted(cause.to_owned()));
    let uncertain = Err(ProcessControlError::Unavailable(cause.to_owned()));
    for pid in [42, 43] {
        manager.observe_skip_result((pid, 123), path, &restricted, &log);
    }
    manager.observe_skip_result((44, 456), path, &uncertain, &log);
    manager.record_pending_log_summaries(0, Instant::now(), &mut log);
    assert!(manager.failure_suppression.is_empty());
    log.entries()
}

#[test]
fn confirmed_restrictions_respect_clear_and_full_capture_only() {
    use crate::config::ActionLogMode;
    let now = Instant::now();
    for interruption in [
        None,
        Some(ActionLogMode::Warning),
        Some(ActionLogMode::Error),
        Some(ActionLogMode::Off),
    ] {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        let restricted = Ok(GpuPriorityApplyOutcome::Win32kRestricted(
            "query status".into(),
        ));
        manager.observe_skip_result((42, 100), r"C:\apps\queued.exe", &restricted, &log);
        if let Some(mode) = interruption {
            log.set_mode(mode);
            manager.observe_skip_result((43, 101), r"C:\apps\hidden.exe", &restricted, &log);
            assert!(manager.restriction_log.pending.is_empty());
            log.set_mode(ActionLogMode::Full);
        } else {
            log.clear();
        }
        manager.record_pending_log_summaries(0, now, &mut log);
        assert!(log.entries().is_empty());
        manager.observe_skip_result((44, 102), r"C:\apps\fresh.exe", &restricted, &log);
        manager.record_pending_log_summaries(0, now, &mut log);
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].process_id, Some(44));
        assert_eq!(entries[0].process_name, "fresh.exe");
        assert_eq!(entries[0].result, ActionLogResult::SkippedInfo);
    }
}

#[test]
fn gpu_skip_diagnostics_respect_capture_mode() {
    use crate::config::ActionLogMode;
    for mode in [
        ActionLogMode::Off,
        ActionLogMode::Error,
        ActionLogMode::Warning,
        ActionLogMode::Full,
    ] {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        log.set_mode(mode);
        let missing = Err(ProcessControlError::Unavailable(
            "GPU priority set returned NTSTATUS 0xC000000D.".into(),
        ));
        manager.observe_skip_result((82, 100), r"C:\Apps\worker.exe", &missing, &log);
        let capturing = matches!(mode, ActionLogMode::Warning | ActionLogMode::Full);
        assert_eq!(manager.warning_log.pending.len(), usize::from(capturing));
        manager.record_pending_log_summaries(0, Instant::now(), &mut log);
        assert_eq!(log.entries().len(), usize::from(capturing));
        assert!(manager.warning_log.pending.is_empty());
    }
}

#[test]
fn gpu_skip_details_do_not_cross_clear_or_capture_interruptions() {
    use crate::config::ActionLogMode;
    let now = Instant::now();
    let due = now + GPU_PRIORITY_SUMMARY_LOG_INTERVAL;
    let missing = Err(ProcessControlError::Unavailable(
        "GPU priority unavailable.".into(),
    ));
    for interruption in [None, Some(ActionLogMode::Off), Some(ActionLogMode::Error)] {
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(8);
        manager.observe_skip_result((1, 10), r"C:\Apps\initial.exe", &missing, &log);
        manager.record_pending_log_summaries(0, now, &mut log);
        manager.observe_skip_result((2, 20), r"C:\Apps\queued.exe", &missing, &log);
        manager.record_pending_log_summaries(0, now + Duration::from_secs(1), &mut log);
        assert_eq!(manager.warning_log.pending.len(), 1);
        if let Some(mode) = interruption {
            log.set_mode(mode);
            // Off also exercises a recording interruption entirely between scans.
            if mode == ActionLogMode::Error {
                manager.observe_skip_result((3, 30), r"C:\Apps\hidden.exe", &missing, &log);
                assert!(manager.warning_log.pending.is_empty());
            }
            log.set_mode(ActionLogMode::Warning);
        } else {
            log.clear();
        }
        manager.observe_skip_result((2, 20), r"C:\Apps\queued.exe", &missing, &log);
        manager.record_pending_log_summaries(0, due, &mut log);
        assert_eq!(log.entries().len(), usize::from(interruption.is_some()));
        manager.observe_skip_result((4, 40), r"C:\Apps\fresh.exe", &missing, &log);
        log.set_mode(ActionLogMode::Full);
        manager.record_pending_log_summaries(0, due, &mut log);
        let entries = log.entries();
        assert_eq!(entries.last().unwrap().process_id, Some(4));
        assert!(entries
            .iter()
            .all(|entry| !entry.reason.contains("queued.exe")
                && !entry.reason.contains("hidden.exe")));
    }
}

#[test]
fn repeated_gpu_policy_scans_reuse_clean_checks_and_preserve_skip_behavior() {
    use crate::{
        action_log::ActionLogLevel,
        control::gpu_priority::{scan_controller, ScanFailure},
    };

    const PASSES: usize = 10;
    let settings = GpuPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_priority: ProcessGpuPrioritySetting::Idle,
        preserve_background_priority: false,
        ..Default::default()
    };
    let observed = ProcessInfo {
        id: 42,
        creation_time: Some(7),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "app-42.exe".into(),
        image_path: Some(r"C:\Apps\app-42.exe".into()),
    };
    for (restriction, failure, queries, expected_events, expected_log) in [
        (None, None, 1, &["open", "query"][..], None),
        (
            Some(true),
            Some(ScanFailure::QueryInvalidParameter),
            1,
            &["open", "query", "probe"][..],
            Some((
                ActionLogResult::SkippedInfo,
                ActionLogLevel::Information,
                "0xC000000D",
            )),
        ),
        (
            None,
            Some(ScanFailure::QueryInvalidParameter),
            10,
            &["open", "query", "probe"][..],
            Some((
                ActionLogResult::Skipped,
                ActionLogLevel::Warning,
                "0xC000000D",
            )),
        ),
        (
            None,
            Some(ScanFailure::Unavailable),
            10,
            &["open", "query"][..],
            Some((
                ActionLogResult::Skipped,
                ActionLogLevel::Warning,
                "GPU context unavailable",
            )),
        ),
    ] {
        let (mut controller, events) = scan_controller(restriction, failure, PASSES);
        let mut manager = GpuPriorityManager::default();
        let mut log = ActionLog::new(32);
        for pass in 0..PASSES {
            let mut observations = CycleObservations::with_adaptive_cpu_sample(
                vec![observed.clone()],
                Some(observed.id),
                None,
            );
            observations.set_reuse_priority_checks(pass != 0);
            let status = manager.update(
                &mut controller,
                &settings,
                &ProcessGuardSettings::default(),
                true,
                true,
                Some(observed.id),
                &mut observations,
                &mut log,
            );
            assert_eq!(status.scanned_processes, 1);
            assert_eq!(status.skipped_processes, usize::from(failure.is_some()));
            assert_eq!(status.failed_processes, 0);
            assert_eq!(status.denied_processes, 0);
            assert_eq!(status.adjusted_processes, 0);
            assert!(status.auto_excluded_processes.is_empty());
            assert!(status.last_error.is_none());
        }
        assert!(!controller.has_managed_state());
        let events = events.lock().unwrap();
        assert_eq!(*events, expected_events.repeat(queries));
        let entries = log.entries();
        if let Some((result, level, cause)) = expected_log {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].process_id, Some(42));
            assert_eq!(entries[0].result, result);
            assert_eq!(entries[0].result.level(), level);
            assert!(entries[0].reason.contains(cause));
        } else {
            assert!(entries.is_empty());
        }
    }
}
