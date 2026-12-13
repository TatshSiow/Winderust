use super::*;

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
