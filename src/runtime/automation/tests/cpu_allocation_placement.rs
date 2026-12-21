use super::super::placement_generation::CpuAllocationManager;
use super::super::static_placement::StaticPlacement;
use crate::{
    action_log::{ActionLog, ActionLogFeature},
    config::{CpuAllocationRule, CpuAllocationSettings, ProcessGuardSettings},
    control::{
        cpu_allocation::{
            placement_fixture::{
                changed_topology, claim, claim_for, with_guarded_affinity, PlacementFixture,
            },
            CpuAllocationCoordinator, CpuAllocationRequest, CpuSetInventory,
        },
        process::ControlOwner,
    },
    cpu_topology::{test_selection, test_topology, CpuSelection},
    features::cpu_control::cpu_allocation::{CpuAllocationMode, CpuAllocationTarget},
    process_values::ProcessInfo,
    runtime::observations::{CycleObservations, ObservationSources},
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
    let result = manager.release_snapshot(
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
fn adaptive_invalidation_rearms_the_same_zone_without_losing_the_fallback_baseline() {
    let mut fixture = PlacementFixture::new();
    fixture.add_worker(43);
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut log = ActionLog::default();
    let run = |manager: &mut CpuAllocationManager,
               fixture: &mut PlacementFixture,
               log: &mut ActionLog| {
        manager.reconcile_targets(
            fixture.coordinator(),
            Ok(&test_topology()),
            ControlOwner::AdaptiveEngine,
            &Default::default(),
            vec![allocation_target(42, 3, true)],
            None,
            Some((
                vec![allocation_target(42, 1, false)],
                vec![allocation_target(43, 14, false)],
            )),
            2,
            true,
            log,
        )
    };

    fixture.fail_next_cpu_sets_apply();
    let failed = run(&mut manager, &mut fixture, &mut log);
    assert_eq!(failed.zone_counts, None);
    assert_eq!(failed.fallback_count, 1);
    assert_eq!(fixture.affinity(42), 3);
    assert!(fixture.cpu_sets(43).is_empty());

    // A new placement context can select the same masks. It must not inherit
    // the old generation's retry deadline or its error.
    fixture.clear_events();
    manager.invalidate_zone_generation();
    let retried = run(&mut manager, &mut fixture, &mut log);
    assert_eq!(retried.zone_counts, Some((1, 1)));
    assert_eq!(retried.fallback_count, 0);
    assert_eq!(retried.snapshot.last_error, None);
    assert_eq!(fixture.affinity(42), 15);
    assert_eq!(fixture.cpu_sets(42), [100]);
    assert_eq!(fixture.cpu_sets(43), [101, 102, 103]);
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|s| *s == "cpu-set-inventory")
            .count(),
        1
    );

    let empty = manager.reconcile_empty_generation(
        fixture.coordinator(),
        ControlOwner::AdaptiveEngine,
        2,
        &mut log,
    );
    assert_eq!(empty.snapshot.failed_processes, 0);
    assert_eq!(empty.snapshot.adjusted_processes, 0);
    assert_eq!(fixture.affinity(42), 15);
    assert!(fixture.cpu_sets(42).is_empty());
    assert!(fixture.cpu_sets(43).is_empty());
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

fn fixed_worker_placement() -> CpuAllocationSettings {
    CpuAllocationSettings {
        enabled: true,
        rules: vec![CpuAllocationRule {
            enabled: true,
            selector: r"C:\Apps\worker.exe".into(),
            focus_selection: test_selection(1),
            visible_window_selection: test_selection(1),
            background_selection: test_selection(1),
        }],
    }
}

#[test]
fn empty_static_pass_keeps_scan_count_without_topology_or_path_reads() {
    for mut placement in [
        StaticPlacement::cpu_sets_soft(),
        StaticPlacement::processor_affinity_hard(),
    ] {
        let mut fixture = PlacementFixture::new();
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: || {
                Ok(vec![ProcessInfo {
                    creation_time: Some(7),
                    is_critical: Some(false),
                    can_set_information: true,
                    ..ProcessInfo::from_entry(42, 0, "unrelated.exe".into())
                }])
            },
            current_process_id: || 1,
            current_session_id: || Some(3),
            process_metadata: |_, paths| assert!(!paths),
            verified_path: |_| panic!("unrelated process"),
            cpu_topology: || panic!("nothing to reconcile"),
            ..Default::default()
        });
        let status = placement.update(
            fixture.coordinator(),
            &fixed_worker_placement(),
            &[],
            &ProcessGuardSettings::default(),
            true,
            true,
            &mut observations,
            &mut ActionLog::default(),
        );
        assert_eq!(
            status,
            crate::features::cpu_control::cpu_allocation::CpuAllocationSnapshot {
                enabled: true,
                scanned_processes: 1,
                ..Default::default()
            }
        );
        assert!(placement
            .take_settled_release_status(fixture.coordinator())
            .is_none());
    }
}

#[test]
fn static_release_error_masks_the_original_pause_until_the_owning_coordinator_settles() {
    for (mut placement, owner, request) in [
        (
            StaticPlacement::cpu_sets_soft(),
            ControlOwner::CpuSetsSoft,
            CpuAllocationRequest::SoftCpuSets {
                selection: test_selection(1),
            },
        ),
        (
            StaticPlacement::processor_affinity_hard(),
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(1),
            },
        ),
    ] {
        let mut fixture = PlacementFixture::new();
        let topology = test_topology();
        fixture
            .coordinator()
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&topology),
                claim(owner, request, 7),
                true,
            )
            .unwrap();
        if owner == ControlOwner::CpuSetsSoft {
            fixture.fail_next_cpu_sets_apply();
        } else {
            fixture.fail_next_affinity_apply();
        }
        let power_pause = owner == ControlOwner::CpuSetsSoft;
        let failed = if power_pause {
            placement.pause_for_power_source(fixture.coordinator(), &mut ActionLog::default())
        } else {
            let mut observations = CycleObservations::with_sources(ObservationSources {
                current_session_id: || Some(3),
                process_entries: || Err("catalog unavailable".into()),
                cpu_topology: || panic!("missing catalog"),
                ..Default::default()
            });
            placement.update(
                fixture.coordinator(),
                &fixed_worker_placement(),
                &[],
                &ProcessGuardSettings::default(),
                true,
                true,
                &mut observations,
                &mut ActionLog::default(),
            )
        };
        assert_eq!(failed.failed_processes, 1);
        assert!(failed.last_error.is_some());
        assert!(failed.observation_paused);
        assert_eq!(failed.waiting_for_power_source, power_pause);
        assert_ne!(failed.last_error.as_deref(), Some("catalog unavailable"));
        assert!(fixture.coordinator().has_pending_release_retry());
        assert!(placement
            .take_settled_release_status(fixture.coordinator())
            .is_none());

        // A focus-only pass cannot bypass the coordinator's pending release.
        fixture
            .coordinator()
            .reconcile_pending(Ok(&topology), true, false);
        assert!(placement
            .take_settled_release_status(fixture.coordinator())
            .is_none());
        let retry = fixture
            .coordinator()
            .reconcile_pending(Ok(&topology), true, true);
        assert_eq!(retry.releases.restored_owners, [owner]);
        assert!(!fixture.coordinator().has_pending_release_retry());
        let settled = placement
            .take_settled_release_status(fixture.coordinator())
            .unwrap();
        assert!(settled.enabled && settled.observation_paused);
        assert_eq!(settled.waiting_for_power_source, power_pause);
        assert_eq!(
            settled.last_error.as_deref(),
            (!power_pause).then_some("catalog unavailable")
        );
        assert_eq!(settled.failed_processes, 0);
        assert!(placement
            .take_settled_release_status(fixture.coordinator())
            .is_none());
    }
}

#[test]
fn changed_foreground_identity_pauses_both_allocation_modes() {
    let foreground_process = ProcessInfo {
        id: std::process::id(),
        creation_time: Some(0),
        parent_id: None,
        session_id: None,
        user_name: None,
        is_service_account: None,
        is_critical: None,
        can_set_information: false,
        name: "test process".to_owned(),
        image_path: None,
    };
    for mut manager in [
        StaticPlacement::cpu_sets_soft(),
        StaticPlacement::processor_affinity_hard(),
    ] {
        let mut observations = CycleObservations::with_processes(vec![foreground_process.clone()])
            .with_foreground_source(|| Some(std::process::id()));
        let mut coordinator = CpuAllocationCoordinator::default();
        let mut action_log = ActionLog::default();
        let mut settings = CpuAllocationSettings {
            enabled: true,
            rules: vec![CpuAllocationRule {
                enabled: true,
                selector: r"C:\Apps\Worker\worker.exe".into(),
                focus_selection: test_selection(1),
                visible_window_selection: test_selection(2),
                background_selection: test_selection(2),
            }],
        };
        let mut update = |settings: &CpuAllocationSettings| {
            manager.update(
                &mut coordinator,
                settings,
                &[],
                &ProcessGuardSettings::default(),
                true,
                true,
                &mut observations,
                &mut action_log,
            )
        };

        assert!(update(&settings).observation_paused);

        settings.rules[0].focus_selection = settings.rules[0].background_selection.clone();
        let independent = update(&settings);
        assert!(!independent.observation_paused);
        assert_eq!(independent.scanned_processes, 1);
    }
}

#[test]
#[ignore = "requires Windows group 0 with two available processors; modifies a disposable process"]
fn native_guarded_hard_affinity_applies_and_restores_an_owned_process() {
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
        let mut manager = StaticPlacement::processor_affinity_hard();
        let mut coordinator = CpuAllocationCoordinator::default();
        let mut log = ActionLog::default();
        let mut update = |guard: &ProcessGuardSettings| {
            let snapshot = manager.update(
                &mut coordinator,
                &settings,
                &[],
                guard,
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
