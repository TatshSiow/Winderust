use super::*;

#[test]
fn repeated_failures_suppress_future_cpu_allocation_attempts_once() {
    let mut manager = CpuAllocationManager::default();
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
    assert!(
        manager
            .check_process_suppression(43, "app.exe", r"C:/Apps/app.exe", &mut log)
            .suppressed
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_name, "app.exe");
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
}

#[test]
fn configured_action_log_feature_is_used_for_suppression_entries() {
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::ProcessorAffinityHard);
    let mut log = ActionLog::new(8);

    manager.record_process_failure("app.exe");
    manager.record_process_failure("app.exe");
    manager.record_process_failure("app.exe");
    assert!(manager.is_process_suppressed(42, "app.exe", &mut log));

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].feature, ActionLogFeature::ProcessorAffinityHard);
    assert!(entries[0].reason.contains("Processor Affinity (Hard)"));
}

#[test]
fn restorations_are_logged_against_the_actual_managed_owner() {
    let mut log = ActionLog::new(8);

    record_cpu_allocation_restorations(
        vec![
            ControlOwner::CpuSetsSoft,
            ControlOwner::AdaptiveEngine,
            ControlOwner::CpuSetsSoft,
            ControlOwner::InstanceBalancing,
        ],
        "settings changed",
        &mut log,
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].feature, ActionLogFeature::CpuSetsSoft);
    assert!(entries[0].reason.contains("2 CPU allocation properties"));
    assert_eq!(entries[1].feature, ActionLogFeature::InstanceBalancing);
    assert!(entries[1].reason.contains("1 CPU allocation property"));
    assert_eq!(entries[2].feature, ActionLogFeature::AdaptiveEngine);
}

#[test]
fn cross_owner_release_failure_is_not_charged_to_the_releasing_status() {
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut failures = CpuAllocationFailures::default();
    let mut log = ActionLog::new(8);

    manager.merge_release_summary(
        CpuAllocationReleaseSummary {
            restored_owners: Vec::new(),
            failures: vec![
                crate::control::cpu_allocation::CpuAllocationReleaseFailure {
                    owner: ControlOwner::CpuSetsSoft,
                    process_id: 42,
                    process_name: "worker.exe".to_owned(),
                    property: "CPU Sets (Soft)",
                    error: ProcessControlError::Failed("injected restoration failure".to_owned()),
                },
            ],
        },
        ControlOwner::AdaptiveEngine,
        &mut log,
        "settings changed",
        &mut failures,
    );

    assert_eq!(failures.count, 0);
    assert!(failures.last_error.is_none());
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].feature, ActionLogFeature::CpuSetsSoft);
    assert_eq!(entries[0].result, ActionLogResult::Failed);
}

#[test]
fn pending_handoff_application_uses_the_effective_owner_log() {
    let mut log = ActionLog::new(8);

    record_cpu_allocation_reconciliation(
        CpuAllocationReconciliationSummary {
            applications: vec![
                crate::control::cpu_allocation::CpuAllocationReconciledApplication {
                    owner: ControlOwner::AdaptiveEngine,
                    process_id: 42,
                    process_name: "worker.exe".to_owned(),
                    request: CpuAllocationRequest::HardAffinity {
                        selection: crate::cpu_topology::test_selection(0b0011),
                    },
                },
                crate::control::cpu_allocation::CpuAllocationReconciledApplication {
                    owner: ControlOwner::InstanceBalancing,
                    process_id: 43,
                    process_name: "balanced.exe".to_owned(),
                    request: CpuAllocationRequest::SoftCpuSets {
                        selection: crate::cpu_topology::test_selection(0b0011),
                    },
                },
            ],
            ..Default::default()
        },
        &mut log,
    );

    let entries = log.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].feature, ActionLogFeature::AdaptiveEngine);
    assert_eq!(entries[0].result, ActionLogResult::Applied);
    assert!(entries[0].reason.contains("Processor Affinity (Hard)"));
    assert_eq!(entries[1].feature, ActionLogFeature::InstanceBalancing);
    assert!(entries[1].reason.contains("Instance Balancing"));
}

#[test]
fn first_cpu_allocation_suppression_reports_auto_exclusion_once() {
    let mut manager = CpuAllocationManager::with_action_log_feature(ActionLogFeature::CpuSetsSoft);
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
