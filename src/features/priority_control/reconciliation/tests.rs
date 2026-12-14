use super::*;
use crate::{config::ProcessIoPriority, control::io_priority::IoPriorityPreservation};
use std::cell::Cell;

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

pub(in crate::features::priority_control) fn sibling_processes() -> CycleObservations {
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
fn suppression_keeps_each_instance_active_and_excludes_the_path_once() {
    let mut observations = sibling_processes();
    let guard = ProcessGuardSettings::default();
    let scan = scan(&guard, &mut observations);
    let mut tracker = ExecutionFailureTracker::default();
    let path = r"C:\Apps\app.exe";
    for _ in 0..crate::rules::execution_failure_suppression_threshold() {
        tracker.record_process_failure(path);
    }
    let targets = scan
        .select(
            &mut observations,
            &PriorityCheckCache::default(),
            &tracker,
            |_, _, allow| allow.then_some(()),
            |_| false,
        )
        .unwrap();
    assert!(targets.contains_instance(42, 420));
    assert!(!targets.contains_instance(42, 421));
    let plan = targets.prepare(
        &mut tracker,
        ActionLogFeature::IoPriority,
        "I/O Priority",
        &mut ActionLog::default(),
    );
    assert_eq!(plan.skipped_processes, 2);
    assert_eq!(plan.auto_excluded_processes, [path]);
    assert_eq!(plan.pending.len(), 0);
    assert_eq!(
        plan.active,
        BTreeSet::from([
            ProcessTargetKey::new(42, 420, Path::new(path)),
            ProcessTargetKey::new(43, 430, Path::new(path)),
        ])
    );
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
    let mut tracker = ExecutionFailureTracker::default();
    let mut log = ActionLog::default();
    let seed_plan = seed
        .select(
            &mut seed_observations,
            &PriorityCheckCache::default(),
            &tracker,
            evaluate,
            |_| false,
        )
        .unwrap()
        .prepare(
            &mut tracker,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            &mut log,
        );
    let mut verified = PriorityCheckCache::default();
    for target in seed_plan.pending {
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
        .unwrap()
        .prepare(
            &mut tracker,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            &mut log,
        );
    let full = next
        .select(
            &mut next_observations,
            &PriorityCheckCache::default(),
            &tracker,
            evaluate,
            |_| false,
        )
        .unwrap()
        .prepare(
            &mut tracker,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            &mut log,
        );

    assert_eq!(evaluated.get(), 3);
    assert_eq!(incremental.active, full.active);
    assert_eq!(incremental.active.len(), 4);
    assert!(!incremental.active.contains(&ProcessTargetKey::new(
        14,
        140,
        Path::new(r"C:\E\app.exe"),
    )));
    let mut applied = Vec::new();
    let mut preserved = 0;
    for (target, reference) in incremental.pending.zip(full.pending) {
        assert_eq!(
            (target.process.id, target.policy),
            (reference.process.id, reference.policy)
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
        .unwrap()
        .prepare(
            &mut tracker,
            ActionLogFeature::IoPriority,
            "I/O Priority",
            &mut log,
        );
    assert_eq!(steady.active.len(), 4);
    for target in steady.pending {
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
    let plan = baseline.prepare(
        &mut tracker,
        ActionLogFeature::IoPriority,
        "I/O Priority",
        &mut ActionLog::default(),
    );
    let sibling = plan.pending.last().unwrap();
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
