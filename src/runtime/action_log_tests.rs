use std::sync::Arc;

use crate::{
    action_log::{
        ActionLog, ActionLogFeature, ActionLogResult, DEFAULT_ACTION_LOG_CAPACITY,
        MUTATION_RECOVERY_BLOCKED,
    },
    config::ActionLogMode,
};

#[test]
fn filtered_skips_do_not_convert_payloads_or_change_log_state() {
    struct Payload<'a>(&'a std::cell::Cell<usize>);
    impl From<Payload<'_>> for String {
        fn from(payload: Payload<'_>) -> Self {
            payload.0.set(payload.0.get() + 1);
            "payload".to_owned()
        }
    }

    for result in [ActionLogResult::SkippedInfo, ActionLogResult::Skipped] {
        for mode in ActionLogMode::ALL {
            let conversions = std::cell::Cell::new(0);
            let mut log = ActionLog::new(1);
            log.set_mode(mode);
            log.record(
                ActionLogFeature::GpuPriority,
                Some(1),
                Payload(&conversions),
                result,
                Payload(&conversions),
            );
            let visible = mode == ActionLogMode::Full
                || (mode == ActionLogMode::Warning && result == ActionLogResult::Skipped);
            assert_eq!(
                conversions.get(),
                if visible { 2 } else { 0 },
                "{mode:?} {result:?}"
            );
            assert_eq!(log.entries().len(), usize::from(visible));
            assert_eq!(log.revision(), u64::from(visible));
            assert!(log.summaries().is_empty());
        }
    }
}

#[test]
fn info_skip_capture_invalidation_preserves_warning_capture() {
    let mut log = ActionLog::new(2);
    let info = log.info_skip_capture_generation().unwrap();
    let warning = log.skip_capture_generation().unwrap();

    log.set_mode(ActionLogMode::Warning);
    assert_eq!(log.info_skip_capture_generation(), None);
    assert_eq!(log.skip_capture_generation(), Some(warning));

    log.set_mode(ActionLogMode::Full);
    let resumed_info = log.info_skip_capture_generation().unwrap();
    assert_ne!(resumed_info, info);
    assert_eq!(log.skip_capture_generation(), Some(warning));

    log.clear();
    assert_ne!(log.info_skip_capture_generation().unwrap(), resumed_info);
    assert_ne!(log.skip_capture_generation().unwrap(), warning);
}

#[test]
fn action_log_keeps_bounded_history() {
    let mut log = ActionLog::new(2);

    log.record(
        ActionLogFeature::CpuLimiter,
        Some(1),
        "a.exe",
        ActionLogResult::Applied,
        "first",
    );
    log.record(
        ActionLogFeature::CpuLimiter,
        Some(2),
        "b.exe",
        ActionLogResult::Applied,
        "second",
    );
    log.record(
        ActionLogFeature::CpuLimiter,
        Some(3),
        "c.exe",
        ActionLogResult::Applied,
        "third",
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].sequence, 2);
    assert_eq!(entries[1].sequence, 3);
    assert_eq!(entries[1].process_name, "c.exe");
}

#[test]
fn action_log_clear_removes_entries_without_resetting_sequence() {
    let mut log = ActionLog::default();
    assert_eq!(log.allocated_entry_capacity(), 0);
    log.record(
        ActionLogFeature::CpuLimiter,
        Some(1),
        "a.exe",
        ActionLogResult::Applied,
        "first",
    );
    let captured = log.entries_snapshot();
    assert!(log.allocated_entry_capacity() < DEFAULT_ACTION_LOG_CAPACITY);
    log.clear();
    assert_eq!(log.allocated_entry_capacity(), 0);
    assert!(log.entries_snapshot().is_empty());
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].reason, "first");
    log.record(
        ActionLogFeature::CpuLimiter,
        Some(2),
        "b.exe",
        ActionLogResult::Applied,
        "second",
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].sequence, 2);
}

#[test]
fn action_log_mode_filters_records() {
    let mut log = ActionLog::new(8);
    log.set_mode(ActionLogMode::Warning);
    log.record(
        ActionLogFeature::EfficiencyMode,
        Some(1),
        "app.exe",
        ActionLogResult::Applied,
        "applied",
    );
    log.record(
        ActionLogFeature::EfficiencyMode,
        Some(1),
        "app.exe",
        ActionLogResult::Skipped,
        "skipped",
    );
    log.record(
        ActionLogFeature::EfficiencyMode,
        Some(1),
        "app.exe",
        ActionLogResult::Failed,
        "failed",
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
    assert_eq!(entries[1].result, ActionLogResult::Failed);

    let mut error_log = ActionLog::new(8);
    error_log.set_mode(ActionLogMode::Error);
    error_log.record(
        ActionLogFeature::EfficiencyMode,
        Some(1),
        "app.exe",
        ActionLogResult::Skipped,
        "skipped",
    );
    error_log.record(
        ActionLogFeature::EfficiencyMode,
        Some(1),
        "app.exe",
        ActionLogResult::Failed,
        "failed",
    );

    assert_eq!(error_log.entries().len(), 1);
    assert_eq!(error_log.entries()[0].result, ActionLogResult::Failed);

    let captured = log.entries_snapshot();
    log.set_mode(ActionLogMode::Off);
    log.record(
        ActionLogFeature::EfficiencyMode,
        Some(2),
        "other.exe",
        ActionLogResult::Restored,
        "restored",
    );

    assert!(Arc::ptr_eq(&captured, &log.entries_snapshot()));
    assert_eq!(log.entries().len(), 2);
    assert_eq!(
        log.summaries()[&ActionLogFeature::EfficiencyMode].successful_actions,
        2
    );
}

#[test]
fn summaries_are_not_limited_by_history_capacity_or_visibility_mode() {
    let mut log = ActionLog::new(1);
    log.set_mode(ActionLogMode::Off);
    log.record(
        ActionLogFeature::ByFocus,
        None,
        "",
        ActionLogResult::Applied,
        "first",
    );
    log.record(
        ActionLogFeature::ByFocus,
        None,
        "",
        ActionLogResult::Failed,
        "second",
    );

    assert!(log.entries().is_empty());
    assert_eq!(log.allocated_entry_capacity(), 0);
    let summary = &log.summaries()[&ActionLogFeature::ByFocus];
    assert_eq!(summary.successful_actions, 1);
    assert_eq!(summary.failed_actions, 1);
    assert_eq!(summary.last_success.as_ref().unwrap().reason, "first");
    assert_eq!(summary.last_failed.as_ref().unwrap().reason, "second");

    log.clear();
    assert!(log.summaries().is_empty());
}

#[test]
fn recovery_block_fanout_retains_the_first_row_and_counts_all_attempts() {
    let mut log = ActionLog::new(8);
    let feature = ActionLogFeature::ThreadPriority;
    log.record(
        feature,
        Some(42),
        "service.exe",
        ActionLogResult::Applied,
        "Initial priority applied.",
    );
    log.begin_batch();
    log.record(
        feature,
        Some(42),
        "service.exe",
        ActionLogResult::Failed,
        format!("Thread 1: {MUTATION_RECOVERY_BLOCKED}"),
    );
    let captured = log.entries_snapshot();

    for thread_id in 2..=400 {
        if thread_id % 100 == 1 {
            log.begin_batch();
        }
        log.record(
            feature,
            Some(42 + thread_id % 7),
            "service.exe",
            ActionLogResult::Failed,
            format!("Thread {thread_id}: {MUTATION_RECOVERY_BLOCKED}"),
        );
    }

    assert!(Arc::ptr_eq(&captured, &log.entries_snapshot()));
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].result, ActionLogResult::Applied);
    assert_eq!(
        captured[1].reason,
        format!("Thread 1: {MUTATION_RECOVERY_BLOCKED}")
    );
    assert_eq!(captured[1].process_id, Some(42));
    let summary = &log.summaries()[&feature];
    assert_eq!(summary.successful_actions, 1);
    assert_eq!(summary.failed_actions, 400);
    let last_failed = summary.last_failed.as_ref().unwrap();
    assert_eq!(
        last_failed.reason,
        format!("Thread 400: {MUTATION_RECOVERY_BLOCKED}")
    );
    assert_eq!(last_failed.sequence, 401);
    assert_eq!(last_failed.batch_id, 302);
    assert_eq!(log.revision(), 401);
}

#[test]
fn recovery_block_coalescing_preserves_other_features_and_primary_errors() {
    let mut log = ActionLog::new(8);
    let thread_priority = ActionLogFeature::ThreadPriority;
    let cpu_limiter = ActionLogFeature::CpuLimiter;
    let decorated = format!("Thread 100: {MUTATION_RECOVERY_BLOCKED}");
    let access_denied = "Thread 101: Access is denied.";
    let combined_failure = format!("{access_denied} {MUTATION_RECOVERY_BLOCKED}");
    for (feature, reason) in [
        (thread_priority, MUTATION_RECOVERY_BLOCKED),
        (thread_priority, decorated.as_str()),
        (cpu_limiter, MUTATION_RECOVERY_BLOCKED),
        (thread_priority, access_denied),
        (thread_priority, access_denied),
        (thread_priority, combined_failure.as_str()),
        (thread_priority, combined_failure.as_str()),
    ] {
        log.record(
            feature,
            Some(42),
            "service.exe",
            ActionLogResult::Failed,
            reason,
        );
    }

    let entries = log.entries_snapshot();
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].feature, thread_priority);
    assert_eq!(entries[1].feature, cpu_limiter);
    assert_eq!(entries[0].reason, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(entries[1].reason, MUTATION_RECOVERY_BLOCKED);
    assert!(entries[2..4]
        .iter()
        .all(|entry| entry.reason == access_denied));
    assert!(entries[4..]
        .iter()
        .all(|entry| entry.reason == combined_failure));
    assert_eq!(log.summaries()[&thread_priority].failed_actions, 6);
    assert_eq!(log.summaries()[&cpu_limiter].failed_actions, 1);
}

#[test]
fn recovery_block_coalescing_tracks_retained_history_across_capture_mode_and_clear() {
    let mut log = ActionLog::new(1);
    let feature = ActionLogFeature::ThreadPriority;
    let record_failure = |log: &mut ActionLog, reason: &str| {
        log.record(
            feature,
            Some(42),
            "service.exe",
            ActionLogResult::Failed,
            reason,
        );
    };

    log.set_mode(ActionLogMode::Off);
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    assert!(log.entries_snapshot().is_empty());
    assert_eq!(log.summaries()[&feature].failed_actions, 1);

    log.set_mode(ActionLogMode::Error);
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(log.entries_snapshot()[0].sequence, 2);
    record_failure(&mut log, "Access is denied.");
    assert_eq!(log.entries_snapshot()[0].reason, "Access is denied.");
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(log.entries_snapshot()[0].sequence, 4);

    log.set_mode(ActionLogMode::Off);
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    log.set_mode(ActionLogMode::Full);
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(log.entries_snapshot()[0].sequence, 4);
    assert_eq!(log.summaries()[&feature].failed_actions, 6);

    log.clear();
    assert!(log.entries_snapshot().is_empty());
    assert!(log.summaries().is_empty());
    record_failure(&mut log, MUTATION_RECOVERY_BLOCKED);
    assert_eq!(log.entries_snapshot()[0].sequence, 7);
    assert_eq!(log.summaries()[&feature].failed_actions, 1);
}

#[test]
fn action_log_coalesces_repeated_skipped_entries() {
    let mut log = ActionLog::new(8);

    for result in [ActionLogResult::SkippedInfo, ActionLogResult::Skipped] {
        for _ in 0..3 {
            log.record(
                ActionLogFeature::GpuPriority,
                Some(42),
                "service.exe",
                result,
                "Unavailable.",
            );
        }
    }
    log.record(
        ActionLogFeature::GpuPriority,
        Some(42),
        "service.exe",
        ActionLogResult::Skipped,
        "Stopped retrying.",
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].result, ActionLogResult::SkippedInfo);
    assert_eq!(entries[1].result, ActionLogResult::Skipped);
    assert_eq!(entries[0].reason, entries[1].reason);
    assert_eq!(entries[2].reason, "Stopped retrying.");
}

#[test]
fn action_log_records_a_skip_again_after_its_deduplication_window() {
    let mut log = ActionLog::new(8);
    let record_skip = |log: &mut ActionLog| {
        log.record(
            ActionLogFeature::ProcessPriority,
            Some(42),
            "service.exe",
            ActionLogResult::Skipped,
            "Access denied.",
        );
    };
    record_skip(&mut log);
    log.elapse_skip_window();
    record_skip(&mut log);
    record_skip(&mut log);

    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].sequence, entries[0].sequence + 1);
}
