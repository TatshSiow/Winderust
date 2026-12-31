use super::*;
use crate::{
    action_log::{ActionLogEntry, ActionLogFeature, ActionLogResult},
    runtime::automation::{
        adaptive_engine::AdaptiveRestraintProcess, bump_status_generation,
        tests::shared_automation_state,
    },
};
use std::sync::Arc;

impl RuntimeHandle {
    pub(crate) fn publish_suspension_for_report_test(&self, pid: u32, created: u64) {
        let mut state = self.shared.lock_state();
        let features = Arc::make_mut(&mut state.status.feature_status);
        features.app_suspension.suspended_process_instances = vec![(pid, created)];
        bump_status_generation(&self.shared, &mut state);
    }

    /// Detached test intake without the worker, visibility callbacks or self-power watcher.
    pub(crate) fn idle_for_report_test() -> Self {
        Self {
            shared: Arc::new(shared_automation_state(Default::default())),
            lifecycle: Default::default(),
            shutdown_result: Default::default(),
            thread: Default::default(),
            event_watcher: Default::default(),
            input_hook: Default::default(),
            self_power: Default::default(),
            tray_visibility_watcher: Default::default(),
            is_hidden: || true,
        }
    }
}

#[test]
fn repeat_reports_leave_errors_history_and_pending_work_for_the_gui() {
    let runtime = RuntimeHandle::idle_for_report_test();
    {
        let mut state = runtime.shared.lock_state();
        state.status.worker_error = Some("private error".into());
        state.pending_events.foreground_changed = true;
        state
            .pending_auto_exclusions
            .cpu_limiter
            .push("private path".into());
        state.status.action_log_entries = Arc::from([ActionLogEntry {
            sequence: 1,
            batch_id: 1,
            timestamp_epoch_ms: 1,
            feature: ActionLogFeature::ProcessPriority,
            process_id: Some(17),
            process_name: "private.exe".into(),
            result: ActionLogResult::Applied,
            reason: "private reason".into(),
        }]);
        let features = Arc::make_mut(&mut state.status.feature_status);
        features.cpu_limiter.enabled = true;
        features.cpu_limiter.release_pending = true;
        features.cpu_limiter.waiting_for_power_source = true;
        features.cpu_limiter.observation_paused = true;
        features
            .cpu_limiter
            .restore_pending_apps
            .push("private path".into());
        features.timer_resolution.requested_100ns = Some(10_000);
        features.sleep_prevention.system_requested = true;
        bump_status_generation(&runtime.shared, &mut state);
    }
    let status = runtime.try_status_report().unwrap();
    assert_eq!(status, runtime.try_status_report().unwrap());
    assert!(status.worker_error_pending && status.cpu_limiter_release_pending);
    assert_eq!(status.cpu_limiter.pause, Some(Pause::PowerSourceUnknown));
    assert_eq!(status.cpu_limiter_restore_pending_apps, 1);
    assert_eq!(status.timer_resolution_requested_100ns, Some(10_000));
    assert!(status.system_requested);
    assert!(!serde_json::to_string(&status).unwrap().contains("private"));
    // Neither a log entry with a PID nor a path-only record establishes a generation.
    let report = runtime.try_explain_process(17).unwrap();
    assert_eq!(report, runtime.try_explain_process(17).unwrap());
    assert_eq!(report.evidence, ProcessEvidence::Unavailable);
    assert_eq!(runtime.worker_wake_for_test(), (None, 0));
    let gui = runtime.status_snapshot_since(0).unwrap();
    assert_eq!(gui.generation, status.generation);
    assert_eq!(gui.worker_error.as_deref(), Some("private error"));
    assert_eq!(gui.action_log_entries[0].process_name, "private.exe");
    let acknowledged = runtime.try_status_report().unwrap();
    assert_eq!(acknowledged.generation, status.generation);
    assert!(!acknowledged.worker_error_pending);
    let state = runtime.shared.lock_state();
    assert!(state.pending_events.foreground_changed);
    assert_eq!(state.pending_auto_exclusions.cpu_limiter, ["private path"]);
}

#[test]
fn explanation_requires_an_unambiguous_generation_and_a_complete_bounded_audit() {
    let runtime = RuntimeHandle::idle_for_report_test();
    let created = 134_123_456_789_012_345;
    let mut row = AdaptiveRestraintProcess::for_test(
        42,
        "private.exe",
        AdaptiveRestraintState::RestorationPending,
    );
    row.process.creation_time = created;
    let publish = |rows: Vec<AdaptiveRestraintProcess>| {
        let mut state = runtime.shared.lock_state();
        let features = Arc::make_mut(&mut state.status.feature_status);
        features.app_suspension.suspended_process_instances = vec![(1, 12), (42, created)];
        features.adaptive_engine_process.restraint_processes = Some(Arc::from(rows));
        bump_status_generation(&runtime.shared, &mut state);
    };
    let explain = || runtime.try_explain_process(42).unwrap();
    publish(vec![row.clone()]);
    let json = serde_json::to_value(explain()).unwrap();
    assert!(json["observed_age_ms"].is_null());
    assert_eq!(json["evidence"]["state"], "observed");
    assert_eq!(json["evidence"]["creation_time_100ns"], created.to_string());
    assert_eq!(json["evidence"]["app_suspension_claim"], true);
    assert_eq!(
        json["evidence"]["adaptive_restraint"],
        "restoration_pending"
    );
    assert!(!json.to_string().contains("private"));
    row.process.creation_time += 1;
    publish(vec![row.clone()]);
    assert_eq!(explain().evidence, ProcessEvidence::Ambiguous);
    let other = AdaptiveRestraintProcess::for_test(5, "other", AdaptiveRestraintState::Verified);
    let mut rows = vec![other; MAX_RESTRAINT_ROWS];
    publish(rows.clone());
    assert!(matches!(
        explain().evidence,
        ProcessEvidence::Observed { .. }
    ));
    rows.push(row);
    publish(rows);
    assert_eq!(explain().evidence, ProcessEvidence::LimitExceeded);
}

#[test]
fn queries_never_wait_for_intake_or_repair_a_poisoned_lock() {
    let runtime = RuntimeHandle::idle_for_report_test();
    let held = runtime.shared.lock_state();
    assert_eq!(runtime.try_status_report(), Err(ReportUnavailable::Busy));
    assert_eq!(
        runtime.try_explain_process(42),
        Err(ReportUnavailable::Busy)
    );
    drop(held);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = runtime.shared.lock_state();
        panic!("simulate failed intake");
    }));
    assert!(poisoned.is_err());
    assert_eq!(
        runtime.try_status_report(),
        Err(ReportUnavailable::Poisoned)
    );
    assert!(runtime.shared.state.is_poisoned());
    runtime.shared.state.clear_poison();
    runtime.shared.close_intake();
    assert_eq!(runtime.try_status_report(), Err(ReportUnavailable::Stopped));
    assert_eq!(
        runtime.try_explain_process(42),
        Err(ReportUnavailable::Stopped)
    );
}
