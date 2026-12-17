use crate::{
    action_log::{ActionLog, ActionLogFeature},
    config::ProcessGuardSettings,
    control::{
        cpu_allocation::{
            placement_fixture::{
                changed_topology, claim, claim_for, with_guarded_affinity, PlacementFixture,
            },
            CpuAllocationCoordinator, CpuAllocationRequest, CpuSetInventory,
        },
        process::ControlOwner,
    },
    cpu_allocation::{CpuAllocationManager, CpuAllocationMode, CpuAllocationTarget},
    cpu_topology::{test_selection, test_topology, CpuSelection},
};
use std::path::Path;

fn allocation_target(id: u32, mask: u64, hard: bool) -> CpuAllocationTarget {
    CpuAllocationTarget {
        process_id: id,
        process_name: "worker.exe".into(),
        executable_path: r"C:\Apps\worker.exe".into(),
        creation_time: 7,
        selection: test_selection(mask),
        mode: if hard {
            CpuAllocationMode::HardAffinity
        } else {
            CpuAllocationMode::SoftCpuSets
        },
    }
}

#[test]
fn guarded_soft_and_hard_affinity_retry_a_new_instance_after_access_denial() {
    for (hard, owner, feature) in [
        (
            true,
            ControlOwner::ProcessorAffinityHard,
            ActionLogFeature::ProcessorAffinityHard,
        ),
        (
            false,
            ControlOwner::CpuSetsSoft,
            ActionLogFeature::CpuSetsSoft,
        ),
    ] {
        let mut fixture = PlacementFixture::new();
        let name = "searchhost.exe";
        let path = Path::new(r"C:\Windows\SystemApps\SearchPackage").join(name);

        let topology = test_topology();
        let mut manager = CpuAllocationManager::with_action_log_feature(feature);
        let mut log = ActionLog::default();
        let mut process_guard = ProcessGuardSettings::default();
        process_guard.set_enabled(name, false);
        let mut update = |fixture: &mut PlacementFixture, creation_time| {
            let mut target = allocation_target(42, 3, hard);
            target.process_name = name.into();
            target.executable_path = path.to_str().unwrap().into();
            target.creation_time = creation_time;
            manager
                .reconcile_targets(
                    fixture.coordinator(),
                    Ok(&topology),
                    owner,
                    &process_guard,
                    vec![target],
                    None,
                    None,
                    1,
                    true,
                    &mut log,
                )
                .snapshot
        };

        fixture.set_guarded_instance(name, &path, 7, true);
        for _ in 0..2 {
            let snapshot = update(&mut fixture, 7);
            assert_eq!(snapshot.last_error.as_deref(), Some("open denied"));
            assert!(snapshot.auto_excluded_processes.is_empty());
        }
        fixture.set_guarded_instance(name, &path, 8, false);
        assert_eq!(update(&mut fixture, 8).last_error, None);

        if hard {
            assert_eq!(fixture.affinity(42), 3);
        } else {
            assert_eq!(fixture.cpu_sets(42), vec![100, 101]);
        }

        manager.reconcile_empty_generation(fixture.coordinator(), owner, 1, &mut log);
        assert_eq!(fixture.affinity(42), 15);
        assert!(fixture.cpu_sets(42).is_empty());
    }
}

#[test]
fn episode_placement_admits_a_real_restriction_past_an_external_matching_mask() {
    let mut fixture = PlacementFixture::new();
    fixture.add_worker(43);
    fixture.set_external_affinity(3);
    let topology = test_topology();
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut log = ActionLog::default();
    let generation = manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&topology),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        vec![
            allocation_target(42, 3, true),
            allocation_target(43, 3, true),
        ],
        Some(1),
        None,
        2,
        true,
        &mut log,
    );
    assert_eq!(generation.fallback_count, 1);
    assert_eq!(
        fixture
            .coordinator()
            .adaptive_episode_placement_processes()
            .map(|process| process.id)
            .collect::<Vec<_>>(),
        [43]
    );
    manager.reconcile_empty_generation(
        fixture.coordinator(),
        ControlOwner::AdaptiveEngine,
        2,
        &mut log,
    );

    assert_eq!(fixture.affinity(42), 3);
    assert_eq!(fixture.affinity(43), 15);
}

#[test]
fn stale_selection_restores_its_allocation_without_suppressing_apps_or_releasing_valid_owners() {
    let mut fixture = PlacementFixture::new();
    let changed = changed_topology();
    fixture.add_worker(43);
    fixture
        .coordinator()
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(1),
                },
                7,
            ),
            true,
        )
        .unwrap();
    fixture
        .coordinator()
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&changed),
            claim_for(
                43,
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: CpuSelection::from_group_zero_mask(&changed, 3).unwrap(),
                },
                7,
            ),
            true,
        )
        .unwrap();
    let mut manager = CpuAllocationManager::default();
    let mut log = ActionLog::default();
    for _ in 0..4 {
        let result = manager.reconcile_targets(
            fixture.coordinator(),
            Ok(&changed),
            ControlOwner::CpuSetsSoft,
            &Default::default(),
            vec![allocation_target(42, 1, false)],
            None,
            None,
            2,
            true,
            &mut log,
        );
        assert_eq!(result.snapshot.failed_processes, 0);
        assert!(result.snapshot.last_error.is_some());
        assert!(result.snapshot.auto_excluded_processes.is_empty());
        assert!(fixture.cpu_sets(42).is_empty());
        assert_eq!(fixture.affinity(43), 3);
    }
    assert_eq!(
        fixture
            .coordinator()
            .policy_managed_process_count(ControlOwner::CpuSetsSoft),
        0
    );
    assert_eq!(
        fixture
            .coordinator()
            .policy_managed_process_count(ControlOwner::ProcessorAffinityHard),
        1
    );
}

#[test]
fn disabling_adaptive_allocation_preserves_an_explicit_cpu_owner() {
    let mut fixture = PlacementFixture::new();
    for (owner, request) in [
        (
            ControlOwner::CpuSetsSoft,
            CpuAllocationRequest::SoftCpuSets {
                selection: test_selection(1),
            },
        ),
        (
            ControlOwner::AdaptiveEngine,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(3),
            },
        ),
    ] {
        fixture
            .coordinator()
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(owner, request, 7),
                true,
            )
            .unwrap();
    }
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let result = manager.clear_discovered_targets(
        fixture.coordinator(),
        ControlOwner::AdaptiveEngine,
        "Adaptive Engine disabled.",
        &mut ActionLog::default(),
    );
    assert_eq!(result.failed_processes, 0);
    assert!(result.last_error.is_none());
    assert_eq!(fixture.cpu_sets(42), vec![100]);
    assert_eq!(
        fixture
            .coordinator()
            .policy_managed_process_count(ControlOwner::CpuSetsSoft),
        1
    );
    fixture.assert_no_adaptive_claims();
    assert!(!fixture.coordinator().has_pending_reconciliation());
}

#[test]
fn mapping_failure_is_shared_without_suppressing_apps_or_losing_assignments() {
    let mut fixture = PlacementFixture::new();
    fixture.add_worker(43);
    let mut manager = CpuAllocationManager::default();
    let mut log = ActionLog::default();
    let targets = || {
        vec![
            allocation_target(42, 3, false),
            allocation_target(43, 12, false),
        ]
    };
    let reconcile = |manager: &mut CpuAllocationManager,
                     fixture: &mut PlacementFixture,
                     log: &mut ActionLog| {
        manager.reconcile_targets(
            fixture.coordinator(),
            Ok(&test_topology()),
            ControlOwner::CpuSetsSoft,
            &Default::default(),
            targets(),
            None,
            None,
            2,
            true,
            log,
        )
    };
    reconcile(&mut manager, &mut fixture, &mut log);
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| *e == "cpu-set-inventory")
            .count(),
        1
    );
    fixture.fail_inventory(true);
    for _ in 0..4 {
        fixture.clear_events();
        let result = reconcile(&mut manager, &mut fixture, &mut log);
        assert!(result.snapshot.auto_excluded_processes.is_empty());
        assert!(result.snapshot.last_error.is_some());
        assert_eq!(
            fixture
                .events()
                .iter()
                .filter(|e| *e == "cpu-set-inventory")
                .count(),
            1
        );
        assert_eq!(fixture.cpu_sets(42), vec![100, 101]);
        assert_eq!(
            fixture
                .coordinator()
                .policy_managed_process_count(ControlOwner::CpuSetsSoft),
            2
        );
    }
    fixture.queue_handoff();
    assert!(!fixture
        .coordinator()
        .reconcile_pending(Ok(&test_topology()), true, false)
        .failures
        .is_empty());
    assert!(!fixture.coordinator().has_pending_immediate_reconciliation());
    assert!(fixture.coordinator().has_pending_release_retry());
    reconcile(&mut manager, &mut fixture, &mut log);
    fixture.assert_only_handoff_retries();
    fixture.clear_events();
    fixture
        .coordinator()
        .reconcile_pending(Ok(&test_topology()), true, false);
    assert!(fixture.events().is_empty());
    fixture.fail_inventory(false);
    fixture
        .coordinator()
        .reconcile_pending(Ok(&test_topology()), true, true);
    assert!(!fixture.coordinator().has_pending_reconciliation());
    assert!(reconcile(&mut manager, &mut fixture, &mut log)
        .snapshot
        .last_error
        .is_none());
    fixture
        .coordinator()
        .release_all_policy(ControlOwner::CpuSetsSoft);
    fixture
        .coordinator()
        .reconcile_pending(Ok(&test_topology()), true, true);
    assert!(fixture.cpu_sets(42).is_empty());
}

#[test]
fn zone_generation_orders_background_first_and_preserves_handoff_baselines() {
    let mut fixture = PlacementFixture::new();
    fixture.add_worker(43);
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut log = ActionLog::default();
    let fallback = || vec![allocation_target(42, 3, true)];
    manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        fallback(),
        None,
        None,
        2,
        true,
        &mut log,
    );
    assert_eq!(fixture.affinity(42), 3);
    let zones = || {
        Some((
            vec![allocation_target(42, 1, false)],
            vec![allocation_target(43, 14, false)],
        ))
    };
    let result = manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        fallback(),
        None,
        zones(),
        2,
        true,
        &mut log,
    );
    assert_eq!(result.zone_counts, Some((1, 1)));
    assert_eq!(fixture.affinity(42), 15);
    let events = fixture.events();
    assert!(
        events
            .iter()
            .position(|e| e == "apply-cpu-sets:[100]")
            .unwrap()
            < events
                .iter()
                .position(|e| e == "apply-cpu-sets:[101, 102, 103]")
                .unwrap()
    );
    let writes = events.iter().filter(|e| *e != "cpu-set-inventory").count();
    manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        fallback(),
        None,
        zones(),
        2,
        true,
        &mut log,
    );
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| *e != "cpu-set-inventory")
            .count(),
        writes,
        "unchanged placement must not write again"
    );
    manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        fallback(),
        None,
        None,
        2,
        true,
        &mut log,
    );
    assert_eq!(fixture.affinity(42), 3);
    assert!(fixture.cpu_sets(43).is_empty());
    manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        Vec::new(),
        None,
        None,
        2,
        true,
        &mut log,
    );
    assert_eq!(fixture.affinity(42), 15);
    assert!(fixture.cpu_sets(42).is_empty());
}

#[test]
fn failed_or_shadowed_background_never_narrows_foreground() {
    for failure in 0..4 {
        let mut fixture = PlacementFixture::new();
        fixture.add_worker(43);
        match failure {
            0 => fixture.fail_next_cpu_sets_apply(),
            1 => fixture.fail_next_commit(),
            2 => {
                fixture
                    .coordinator()
                    .apply_policy_claim(
                        &mut CpuSetInventory::default(),
                        Ok(&test_topology()),
                        claim(
                            ControlOwner::CpuSetsSoft,
                            CpuAllocationRequest::SoftCpuSets {
                                selection: test_selection(3),
                            },
                            7,
                        ),
                        true,
                    )
                    .unwrap();
            }
            _ => {
                fixture.deny_open(42);
            }
        }
        let mut manager =
            CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
        let result = manager.reconcile_targets(
            fixture.coordinator(),
            Ok(&test_topology()),
            ControlOwner::AdaptiveEngine,
            &Default::default(),
            Vec::new(),
            None,
            Some((
                vec![allocation_target(42, 1, false)],
                vec![allocation_target(43, 14, false)],
            )),
            2,
            true,
            &mut ActionLog::default(),
        );
        assert_eq!(result.zone_counts, None);
        assert!(fixture.cpu_sets(43).is_empty());
        assert!(!fixture
            .events()
            .iter()
            .any(|e| e == "apply-cpu-sets:[101, 102, 103]"));
    }
}

#[test]
fn partial_foreground_failure_withdraws_successful_zone_roles() {
    let mut fixture = PlacementFixture::new();
    for id in [43, 44] {
        fixture.add_worker(id);
    }
    fixture.deny_open(44);
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let result = manager.reconcile_targets(
        fixture.coordinator(),
        Ok(&test_topology()),
        ControlOwner::AdaptiveEngine,
        &Default::default(),
        vec![allocation_target(42, 3, true)],
        None,
        Some((
            vec![allocation_target(42, 1, false)],
            vec![
                allocation_target(43, 14, false),
                allocation_target(44, 14, false),
            ],
        )),
        3,
        true,
        &mut ActionLog::default(),
    );
    assert_eq!(result.zone_counts, None);
    assert!(fixture.cpu_sets(43).is_empty());
    // The failed foreground executable is suppressed; no successful zone claim is retained.
    fixture.assert_no_other_adaptive_claims(42);
}

#[test]
#[ignore = "requires Windows group 0 with two available processors; modifies a disposable process"]
fn native_guarded_hard_affinity_applies_and_restores_an_owned_process() {
    use crate::{
        config::{CpuAllocationRule, CpuAllocationSettings},
        runtime::observations::CycleObservations,
    };

    with_guarded_affinity(|process, path, selection, baseline, requested, read_mask| {
        let settings = CpuAllocationSettings {
            enabled: true,
            rules: vec![CpuAllocationRule {
                enabled: true,
                selector: path.to_str().unwrap().into(),
                focus_selection: selection.clone(),
                visible_window_selection: selection.clone(),
                background_selection: selection,
            }],
        };
        let mut guard = ProcessGuardSettings::default();
        let feature = ActionLogFeature::ProcessorAffinityHard;
        let mut manager = CpuAllocationManager::with_action_log_feature(feature);
        let mut coordinator = CpuAllocationCoordinator::default();
        let mut log = ActionLog::default();
        let mut update = |guard: &ProcessGuardSettings| {
            let snapshot = manager.update(
                &mut coordinator,
                ControlOwner::ProcessorAffinityHard,
                &settings,
                &[],
                guard,
                (CpuAllocationMode::HardAffinity, feature),
                true,
                true,
                &mut CycleObservations::with_processes(vec![process.clone()]),
                &mut log,
            );
            assert!(snapshot.last_error.is_none(), "{snapshot:?}");
            snapshot.adjusted_processes
        };
        assert_eq!(update(&guard), 0);
        assert_eq!(read_mask(), baseline);
        guard.set_enabled(&process.name, false);
        assert_eq!(update(&guard), 1);
        let applied = read_mask();
        assert_eq!(applied, requested);
        guard.set_enabled(&process.name, true);
        assert_eq!(update(&guard), 0);
        let restored = read_mask();
        assert_eq!(restored, baseline);
        println!("Processor Affinity (Hard), group 0: baseline {baseline:#x}, requested {requested:#x}, applied {applied:#x}, restored {restored:#x}.");
    });
}
