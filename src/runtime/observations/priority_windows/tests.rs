use super::*;
use std::collections::BTreeSet;

fn process(id: u32, app: &str) -> ProcessInfo {
    ProcessInfo {
        id,
        creation_time: Some(100 + u64::from(id)),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: app.to_owned(),
        image_path: Some(Path::new(r"C:\Apps").join(app)),
    }
}

#[test]
fn isolated_owners_do_not_reuse_or_replace_shared_priority_history() {
    let mut pass =
        CycleObservations::with_processes(vec![process(1, "owner.exe"), process(2, "alias.exe")])
            .with_visible_windows(BTreeSet::from([1]));
    let catalog = pass.processes_with_paths().unwrap();
    let owners = pass.visible_window_process_ids().unwrap();
    pass.sources.verified_path = |row| {
        assert_eq!(row.id, 1);
        row.image_path.as_deref().map(std::borrow::Cow::Borrowed)
    };
    pass.sources.priority_path_match = |candidate, path| {
        assert!(candidate.ends_with("owner.exe"));
        assert!(path.ends_with("alias.exe"));
        (true, true)
    };
    let shared = pass.priority_visible_processes(&catalog, true).unwrap();
    let alias = &catalog[1];
    let path = alias.image_path.as_deref().unwrap();
    assert!(pass.priority_visible_match(&shared, 1, &alias.clone(), path));
    assert_eq!(pass.priority_windows.cached(1), None);
    assert!(pass.priority_visible_match(&shared, 1, alias, path));

    pass.sources.priority_path_match = |_, _| panic!("the shared match should remain cached");
    pass.sources.verified_path = |row| {
        assert_eq!(row.id, 1);
        None
    };
    let isolated = pass.protected_processes(&catalog, owners);
    assert!(isolated.contains(1, path));
    assert!(!isolated.contains(2, catalog[0].image_path.as_deref().unwrap()));

    pass.sources.verified_path = |_| panic!("the shared snapshot is complete");
    let cached = pass.priority_visible_processes(&catalog, true).unwrap();
    assert!(Arc::ptr_eq(&shared, &cached));
    assert!(pass.priority_visible_match(&cached, 1, alias, path));
    assert!(pass.take_priority_visibility().is_some());
}

#[test]
fn focus_passes_match_full_visibility_as_owners_and_processes_change() {
    let mut rows = vec![
        process(1, "a.exe"),
        process(2, "a.exe"),
        process(3, "a.exe"),
        process(4, "b.exe"),
        process(5, "b.exe"),
    ];
    let mut previous = None;
    for (step, owners) in [
        vec![2, 3],
        vec![3],
        vec![3, 5],
        vec![5],
        vec![4],
        vec![4],
        vec![4],
        vec![],
    ]
    .into_iter()
    .enumerate()
    {
        match step {
            4 => rows[4] = process(5, "new.exe"),
            5 => rows[0].creation_time = Some(200),
            6 => rows.swap(0, 3),
            7 => {
                rows.pop();
            }
            _ => {}
        }
        let mut pass = CycleObservations::with_processes(rows.clone())
            .with_visible_windows(owners.into_iter().collect());
        pass.begin_priority_visibility(previous);
        let catalog = pass.processes_with_paths().unwrap();
        let visible = pass.priority_visible_processes(&catalog, true).unwrap();
        for (index, row) in catalog.iter().enumerate() {
            let path = row.image_path.as_deref().unwrap();
            let expected = visible.contains(row.id, path);
            assert_eq!(
                pass.priority_visible_match(&visible, index, row, path),
                expected,
                "step {step}, PID {}",
                row.id
            );
            assert_eq!(pass.priority_windows.cached(index), Some(expected));
        }
        if step == 1 {
            assert!(!pass.priority_windows.removed);
            assert!(pass.priority_windows.added.is_empty());
        }
        if step == 2 {
            assert_eq!(pass.priority_windows.added.len(), 1);
        }
        previous = pass.take_priority_visibility();
    }
}

#[test]
fn only_stable_path_results_for_the_exact_instance_can_cross_passes() {
    let mut pass = CycleObservations::with_processes(vec![
        process(1, "same.exe"),
        process(2, "same.exe"),
        process(3, "other.exe"),
        process(4, "SAME.EXE"),
    ])
    .with_visible_windows(BTreeSet::from([1]));
    let catalog = pass.processes_with_paths().unwrap();
    let visible = pass.priority_visible_processes(&catalog, true).unwrap();
    for (i, row) in catalog.iter().enumerate() {
        pass.priority_visible_match(&visible, i, row, row.image_path.as_deref().unwrap());
    }
    let history = pass.take_priority_visibility().unwrap();
    let stable = |index: usize, row: &ProcessInfo| {
        history.stable_match(index, row, row.image_path.as_deref().unwrap())
    };
    assert_eq!(stable(0, &catalog[0]), None);
    assert_eq!(stable(1, &catalog[1]), Some(true));
    assert_eq!(stable(2, &catalog[2]), Some(false));
    // Case aliases require fresh filesystem confirmation on the next pass.
    assert_eq!(stable(3, &catalog[3]), None);
    assert_eq!(stable(1, &catalog[0]), None);
    assert_eq!(stable(1, &process(2, "other.exe")), None);
    let mut replaced = catalog[1].clone();
    for creation_time in [None, Some(300)] {
        replaced.creation_time = creation_time;
        assert_eq!(stable(1, &replaced), None);
    }
}
