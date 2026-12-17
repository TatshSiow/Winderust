use super::*;
use crate::{config::ProcessIoPriority, process_values::IoPriorityPreservation};
use std::{cell::Cell, collections::BTreeSet};

fn process(id: u32, path: &str) -> ProcessInfo {
    ProcessInfo {
        id,
        creation_time: Some(u64::from(id) * 10),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "app.exe".to_owned(),
        image_path: Some(path.into()),
    }
}

pub(crate) fn sibling_processes() -> CycleObservations {
    CycleObservations::with_processes(vec![
        process(43, "C:/Apps/app.exe"),
        process(42, r"C:\Apps\app.exe"),
    ])
}

fn scan<'a>(
    guard: &'a ProcessGuardSettings,
    observations: &mut CycleObservations,
) -> PriorityScan<'a> {
    // Exercise selection without any Windows queries or controller calls.
    PriorityScan {
        processes: observations.processes_with_paths().unwrap(),
        filter: PriorityTargetFilter::new(99, None, guard),
        detection: PriorityDetection {
            custom_rules: false,
            foreground: true,
            foreground_differs: false,
            visible_window: false,
            child_protection: PriorityChildProtectionSettings {
                focused_app_children: false,
                visible_window_app_children: false,
            },
        },
        foreground_process_id: None,
        foreground_path: None,
        visible: Arc::default(),
    }
}

#[test]
fn late_focus_override_discards_earlier_matches() {
    let mut observations = CycleObservations::with_processes(vec![
        process(42, r"C:\Apps\app.exe"),
        process(43, r"C:\Other\app.exe"),
    ]);
    let guard = ProcessGuardSettings::default();
    let scan = scan(&guard, &mut observations);
    let mut visited = Vec::new();
    let targets = scan.select(
        &mut observations,
        &PriorityCheckCache::default(),
        &ExecutionFailureTracker::default(),
        |path, tier, _| {
            Some(path.starts_with(r"C:\Other") && tier == PriorityProcessTier::Foreground)
        },
        |process| {
            visited.push(process.id);
            false
        },
    );
    assert_eq!(visited, [42, 43]);
    assert!(targets.is_none());
}

#[test]
fn restrictions_see_ineligible_rows_and_only_count_selected_targets() {
    let mut observations = CycleObservations::with_processes(vec![
        process(99, r"C:\Self\app.exe"),
        process(43, r"C:\Apps\app.exe"),
        process(42, r"C:\Other\app.exe"),
        process(44, r"C:\Services\app.exe"),
    ])
    .with_service_process_ids(BTreeSet::from([44]));
    let guard = ProcessGuardSettings::default();
    let scan = scan(&guard, &mut observations);
    let mut visited = Vec::new();
    let targets = scan
        .select(
            &mut observations,
            &PriorityCheckCache::default(),
            &ExecutionFailureTracker::default(),
            |_, _, allow| allow.then_some(()),
            |process| {
                visited.push(process.id);
                process.id != 42
            },
        )
        .unwrap();
    assert_eq!(visited, [99, 43, 42, 44]);
    assert_eq!(targets.skipped_processes, 1);
    assert_eq!(targets.by_pid.len(), 1);
    assert!(matches!(targets.by_pid[&42].path, Cow::Borrowed(_)));
}

#[test]
fn foreground_wins_over_windows_and_only_background_children_are_protected() {
    let mut child = process(43, r"C:\Child\app.exe");
    child.parent_id = Some(42);
    let mut window = process(44, r"C:\Window\app.exe");
    window.parent_id = Some(42);
    let mut observations = CycleObservations::with_processes(vec![
        process(42, r"C:\Focus\app.exe"),
        child,
        window,
        process(45, r"C:\Window\app.exe"),
        process(46, r"C:\Focus\app.exe"),
        process(47, r"C:\Other\app.exe"),
    ])
    .with_visible_windows(BTreeSet::from([42, 44]));
    observations.set_service_process_ids_source(|| Err("unavailable".to_owned()));
    let guard = ProcessGuardSettings::default();
    let mut scan = scan(&guard, &mut observations);
    scan.foreground_process_id = Some(42);
    scan.foreground_path = Some(r"C:\Focus\app.exe".into());
    scan.detection.visible_window = true;
    scan.detection.child_protection = PriorityChildProtectionSettings::default();
    scan.visible = observations
        .priority_visible_processes(&scan.processes, true)
        .unwrap();
    let targets = scan
        .select(
            &mut observations,
            &PriorityCheckCache::default(),
            &ExecutionFailureTracker::default(),
            |_, tier, defaults| {
                assert!(!defaults);
                Some(tier)
            },
            |_| false,
        )
        .unwrap();
    use PriorityProcessTier::{Background, Foreground, VisibleWindow};
    assert_eq!(
        targets
            .by_pid
            .iter()
            .map(|(&id, target)| (id, target.policy))
            .collect::<Vec<_>>(),
        [
            (42, Foreground),
            (44, VisibleWindow),
            (45, VisibleWindow),
            (46, Foreground),
            (47, Background)
        ]
    );
}

#[test]
fn incremental_and_full_plans_agree_and_only_changed_claims_require_windows_checks() {
    use IoPriorityPreservation::{Exact, PreserveHigher, PreserveLower};
    use PriorityProcessTier::{Background, Foreground};

    let a = r"C:\A\app.exe";
    let b = r"C:\B\app.exe";
    let c = r"C:\C\app.exe";
    let d = r"C:\D\app.exe";
    let rows = vec![
        process(10, a),
        process(11, b),
        process(12, c),
        process(13, d),
        process(14, r"C:\E\app.exe"),
    ];
    let guard = ProcessGuardSettings::default();
    let evaluate = |path: &str, tier, allow_default: bool| {
        allow_default.then(|| {
            let value = match (path, tier) {
                (path, _) if path == b => ProcessIoPriority::Low,
                (_, Foreground) => ProcessIoPriority::Normal,
                _ => ProcessIoPriority::VeryLow,
            };
            let preservation = match (path, tier) {
                (path, _) if path == b => Exact,
                (_, Background) => PreserveLower,
                _ => PreserveHigher,
            };
            (value, preservation)
        })
    };
    let mut seed_observations = CycleObservations::with_processes(rows.clone())
        .with_visible_windows(BTreeSet::from([10, 11, 13]));
    let mut seed = scan(&guard, &mut seed_observations);
    seed.foreground_process_id = Some(10);
    seed.foreground_path = Some(a.into());
    seed.detection.visible_window = true;
    seed.visible = seed_observations
        .priority_visible_processes(&seed.processes, true)
        .unwrap();
    let tracker = ExecutionFailureTracker::default();
    let seed_plan = seed
        .select(
            &mut seed_observations,
            &PriorityCheckCache::default(),
            &tracker,
            evaluate,
            |_| false,
        )
        .unwrap();
    let mut verified = PriorityCheckCache::default();
    for target in seed_plan.by_pid.into_values() {
        verified.record_verified(&target, target.process.id == 12);
    }
    let mut prior = verified.take_previous(true);

    // A loses focus, B takes focus with an identical explicit policy, D loses
    // visibility with an equal value but different preservation. E exits.
    let mut next_observations = CycleObservations::with_processes(rows[..4].to_vec())
        .with_visible_windows(BTreeSet::from([10, 11]));
    let mut next = scan(&guard, &mut next_observations);
    next.foreground_process_id = Some(11);
    next.foreground_path = Some(b.into());
    next.detection.visible_window = true;
    next.visible = next_observations
        .priority_visible_processes(&next.processes, true)
        .unwrap();

    let evaluated = Cell::new(0);
    let incremental = next
        .select(
            &mut next_observations,
            &prior,
            &tracker,
            |path, tier, allow| {
                evaluated.set(evaluated.get() + 1);
                evaluate(path, tier, allow)
            },
            |_| false,
        )
        .unwrap();
    let full = next
        .select(
            &mut next_observations,
            &PriorityCheckCache::default(),
            &tracker,
            evaluate,
            |_| false,
        )
        .unwrap();

    assert_eq!(evaluated.get(), 3);
    assert_eq!(incremental.by_pid.len(), 4);
    assert_eq!(full.by_pid.len(), 4);
    assert!(!incremental.contains_instance(14, 140));
    let mut applied = Vec::new();
    let mut preserved = 0;
    for (target, reference) in incremental
        .by_pid
        .into_values()
        .zip(full.by_pid.into_values())
    {
        assert_eq!(
            (
                target.process.id,
                target.creation_time,
                &target.path,
                target.policy
            ),
            (
                reference.process.id,
                reference.creation_time,
                &reference.path,
                reference.policy
            )
        );
        if let Some(skip) = verified.reuse(&mut prior, &target, &tracker) {
            preserved += usize::from(skip);
        } else {
            applied.push(target.process.id);
            verified.record_verified(&target, false);
        }
    }
    assert_eq!(applied, [10, 13]);
    assert_eq!(preserved, 1);
    assert!(!verified.0.contains_key(&14));

    // With unchanged inputs, no policy evaluation or controller work remains.
    let mut prior = verified.take_previous(true);
    let steady = next
        .select(
            &mut next_observations,
            &prior,
            &tracker,
            |_, _, _| panic!("verified policy was evaluated again"),
            |_| false,
        )
        .unwrap();
    assert_eq!(steady.by_pid.len(), 4);
    for target in steady.by_pid.into_values() {
        assert!(verified.reuse(&mut prior, &target, &tracker).is_some());
    }
}

#[test]
fn incremental_rejects_stale_identity_rules_and_same_path_suppression() {
    let path = r"C:\Apps\app.exe";
    let mut observations = sibling_processes();
    let guard = ProcessGuardSettings::default();
    let mut scan = scan(&guard, &mut observations);
    scan.detection.foreground = false;
    let mut tracker = ExecutionFailureTracker::default();
    let mut cache = PriorityCheckCache::default();
    let evaluate = |_: &str, _, allow: bool| allow.then_some(1);
    let baseline = scan
        .select(&mut observations, &cache, &tracker, evaluate, |_| false)
        .unwrap();
    for target in baseline.by_pid.values() {
        cache.record_verified(target, false);
    }
    let mut prior = cache.take_previous(true);

    // The earlier sibling fails after suppression was checked for the plan.
    let sibling = baseline.by_pid.into_values().next_back().unwrap();
    tracker.record_process_failure(path);
    assert_eq!(cache.reuse(&mut prior, &sibling, &tracker), None);
    tracker.clear_process_failure(path);
    assert_eq!(cache.reuse(&mut prior, &sibling, &tracker), Some(false));

    // A settings change revokes all prior proof, including the same PID and path.
    let stale = cache.take_previous(false);
    let changed = scan
        .select(
            &mut observations,
            &stale,
            &tracker,
            |_, _, allow| allow.then_some(2),
            |_| false,
        )
        .unwrap();
    assert_eq!(changed.by_pid[&43].policy, 2);

    for replacement in [
        process(42, r"C:\Other\app.exe"),
        ProcessInfo {
            creation_time: Some(421),
            ..process(42, path)
        },
        ProcessInfo {
            is_service_account: Some(true),
            ..process(42, path)
        },
    ] {
        let mut replacement_observations = CycleObservations::with_processes(vec![replacement]);
        let replacement_scan = PriorityScan {
            processes: replacement_observations.processes_with_paths().unwrap(),
            filter: PriorityTargetFilter::new(99, None, &guard),
            detection: PriorityDetection {
                custom_rules: false,
                foreground: false,
                visible_window: false,
                foreground_differs: false,
                child_protection: Default::default(),
            },
            foreground_process_id: None,
            foreground_path: None,
            visible: Arc::default(),
        };
        let evaluated = Cell::new(false);
        replacement_scan
            .select(
                &mut replacement_observations,
                &prior,
                &tracker,
                |_, _, allow| {
                    evaluated.set(true);
                    allow.then_some(1)
                },
                |_| false,
            )
            .unwrap();
        assert!(evaluated.get());
    }
}

#[test]
fn verification_reuse_requires_complete_input_and_settled_ownership() {
    let mut observations = sibling_processes();
    let guard = ProcessGuardSettings::default();
    let mut scan = scan(&guard, &mut observations);
    scan.detection.foreground = false;
    let mut cache = PriorityCheckCache::default();
    let tracker = ExecutionFailureTracker::default();
    let selection = scan
        .select(
            &mut observations,
            &cache,
            &tracker,
            |_, _, _| Some(1),
            |_| false,
        )
        .unwrap();
    let target = &selection.by_pid[&42];
    for (complete, failures, pending) in [(false, 0, false), (true, 1, false), (true, 0, true)] {
        cache.record_verified(target, false);
        assert!(!cache.after_release(complete, failures, || {
            assert!(complete && failures == 0);
            pending
        }));
        assert!(cache.0.is_empty());
    }
    cache.record_verified(target, false);
    assert!(cache.after_release(true, 0, || false));
    let ordinary = ProcessControlError::Failed("apply".into());
    cache.after_apply_error(&ordinary, || false);
    assert!(!cache.0.is_empty());
    cache.after_apply_error(&ordinary, || true);
    assert!(cache.0.is_empty());
    cache.after_apply_error(&ordinary, || panic!("empty cache"));
    cache.record_verified(target, false);
    cache.after_apply_error(&ProcessControlError::Recovery("begin".into()), || {
        panic!("known failure")
    });
    assert!(cache.0.is_empty());
}

#[test]
fn a_verified_check_cannot_supply_an_uncertain_rule_or_survive_its_omission() {
    use crate::config::{
        executable_identity::ComparisonFixture, ExecutableSelector, IoPrioritySettings,
        ProcessExclusionRule, ProcessIoPrioritySetting,
    };
    let guard = ProcessGuardSettings::default();
    let settings = IoPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        exclusions: vec![
            ProcessExclusionRule {
                enabled: true,
                selector: ExecutableSelector::from_name("app.exe").unwrap(),
                io_background_priority: Some(ProcessIoPrioritySetting::Low),
                ..Default::default()
            },
            ProcessExclusionRule {
                enabled: true,
                selector: r"C:\APPS\APP.EXE".to_owned().into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let tracker = ExecutionFailureTracker::default();
    let mut checked = PriorityCheckCache::default();
    // Same generation and tier throughout. An uncertain path interrupts a verified name rule.
    for (path_match, expected, reused) in [
        (Some(false), 2, 0),
        (Some(false), 2, 2),
        (None, 0, 0),
        (Some(false), 2, 0),
        (Some(true), 0, 0),
    ] {
        let mut prior = checked.take_previous(true);
        let mut pass = sibling_processes()
            .with_session_source(|| Some(1))
            .with_service_process_ids(BTreeSet::new());
        let scan = super::super::io_priority::scan(&settings, &guard, true, None, &mut pass)
            .unwrap_or_else(|pause| panic!("{}", pause.reason));
        let identity = ComparisonFixture {
            name: Some(true),
            path: path_match,
        };
        let targets = scan
            .select(
                &mut pass,
                &prior,
                &tracker,
                |path, _, _| {
                    settings
                        .override_for(path, false, false, &identity)
                        .resolve(|| panic!("no default"))
                },
                |_| false,
            )
            .unwrap();
        assert!(targets.observations_complete);
        assert_eq!(targets.by_pid.len(), expected);
        let mut count = 0;
        for target in targets.by_pid.into_values() {
            if checked.reuse(&mut prior, &target, &tracker).is_some() {
                count += 1;
            } else {
                checked.record_verified(&target, false);
            }
        }
        assert_eq!(count, reused);
    }
}
