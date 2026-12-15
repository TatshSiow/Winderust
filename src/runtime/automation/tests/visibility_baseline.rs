use crate::{
    foreground::{process_list::VERIFIED_PROCESS_PATH_LOOKUP, ProcessInfo, ProtectedProcesses},
    runtime::observations::CycleObservations,
};
use std::{cell::RefCell, collections::BTreeSet, path::Path, sync::Arc};

#[derive(Default)]
struct VisibilityReads {
    recovery_available: bool,
    enumerations: usize,
    owner_lookups: [usize; 2],
}

thread_local! {
    static VISIBILITY_READS: RefCell<VisibilityReads> = RefCell::default();
}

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
        image_path: (id >= 3).then(|| Path::new(r"C:\Apps").join(app)),
    }
}

fn recover_second_owner() -> fn(&ProcessInfo) -> Option<std::path::PathBuf> {
    VISIBILITY_READS.set(VisibilityReads::default());
    VERIFIED_PROCESS_PATH_LOOKUP.replace(|owner| {
        assert_eq!(owner.creation_time, Some(100 + u64::from(owner.id)));
        VISIBILITY_READS.with_borrow_mut(|reads| {
            reads.owner_lookups[owner.id as usize - 1] += 1;
            match (owner.id, reads.recovery_available) {
                (1, false) | (2, true) => Some(Path::new(r"C:\Apps").join(&owner.name)),
                _ => None,
            }
        })
    })
}

#[test]
fn trace_shared_visibility_after_owner_path_lookup_recovers() {
    let original_lookup = recover_second_owner();
    let rows = [
        process(1, "a.exe"),
        process(2, "b.exe"),
        process(3, "a.exe"),
        process(4, "b.exe"),
    ];
    // A complete earlier pass cached both siblings as background.
    let mut previous =
        CycleObservations::with_processes(rows.to_vec()).with_visible_windows(BTreeSet::new());
    let previous_catalog = previous.processes_with_paths().unwrap();
    let empty = previous
        .priority_visible_processes(&previous_catalog, true)
        .unwrap();
    for (index, row) in previous_catalog.iter().enumerate().skip(2) {
        assert!(!previous.priority_visible_match(
            &empty,
            index,
            row,
            row.image_path.as_deref().unwrap()
        ));
    }
    let mut pass =
        CycleObservations::with_processes(rows.into()).with_visible_window_source(|| {
            VISIBILITY_READS.with_borrow_mut(|reads| reads.enumerations += 1);
            Some(BTreeSet::from([1, 2]))
        });
    pass.begin_priority_visibility(previous.take_priority_visibility());
    let catalog = pass.processes_with_paths().unwrap();
    let classify_siblings = |pass: &mut CycleObservations, visible: &ProtectedProcesses| {
        [2, 3].map(|index| {
            let sibling = &catalog[index];
            let path = sibling.image_path.as_deref().unwrap();
            pass.process_window_flags(index, sibling, path, None, None, Some(visible))
                .1
        })
    };
    let direct_owners = |visible: &ProtectedProcesses| {
        [1, 2].map(|id| visible.contains(id, Path::new(r"C:\Apps\unknown.exe")))
    };
    let trace = |stage, visible, siblings| {
        VISIBILITY_READS.with_borrow(|reads| {
            println!(
                "V1 {stage}: owners={:?} siblings={siblings:?} enumerations={} owner lookups={:?}",
                direct_owners(visible),
                reads.enumerations,
                reads.owner_lookups
            );
        });
    };

    let first = pass.priority_visible_processes(&catalog, true).unwrap();
    let first_siblings = classify_siblings(&mut pass, &first);
    trace("first consumer", &first, first_siblings);
    assert_eq!(direct_owners(&first), [true, true]);
    assert_eq!(first_siblings, [true, false]);
    VISIBILITY_READS.with_borrow_mut(|reads| {
        assert_eq!(reads.enumerations, 1);
        assert_eq!(reads.owner_lookups, [1, 1]);
        reads.recovery_available = true;
    });

    // CPU rules and Memory Trim request the same owner snapshot directly.
    let owners = pass.visible_window_process_ids().unwrap();
    let second = pass.visible_apps_for_owners(&catalog, owners);
    let recovered = classify_siblings(&mut pass, &second);
    trace("later consumer", &second, recovered);
    assert_eq!(direct_owners(&second), [true, true]);
    assert_eq!(recovered, [true, true]);
    assert_eq!(classify_siblings(&mut pass, &first), [true, false]);
    assert!(!second.contains(5, Path::new(r"C:\Other\b.exe")));
    let third = pass.priority_visible_processes(&catalog, true).unwrap();
    assert!(Arc::ptr_eq(&second, &third));
    VISIBILITY_READS.with_borrow(|reads| {
        assert_eq!(reads.enumerations, 1);
        assert_eq!(reads.owner_lookups, [1, 2]);
    });
    assert!(pass.take_priority_visibility().is_some());

    let fresh = ProtectedProcesses::capture(&catalog, None, BTreeSet::from([1, 2]), None, None);
    let fresh_siblings = classify_siblings(&mut pass, &fresh);
    trace("uncached capture", &fresh, fresh_siblings);
    assert_eq!(fresh_siblings, [false, true]);
    VERIFIED_PROCESS_PATH_LOOKUP.set(original_lookup);
}

#[test]
fn partial_window_paths_retry_once_per_consumer_and_never_become_history() {
    VISIBILITY_READS.set(VisibilityReads::default());
    let original = VERIFIED_PROCESS_PATH_LOOKUP.replace(|row| {
        assert_eq!((row.id, row.creation_time), (1, Some(101)));
        VISIBILITY_READS.with_borrow_mut(|reads| reads.owner_lookups[0] += 1);
        None
    });
    let path = Path::new(r"C:\Apps\a.exe");
    let mut rows = [1, 2, 3].map(|id| process(id, "a.exe"));
    rows[1].creation_time = None;
    // One unreadable path, one missing generation and a PID absent from the catalog.
    let mut pass = CycleObservations::with_processes(rows.into())
        .with_visible_windows(BTreeSet::from([1, 2, 4]));
    let catalog = pass.processes_with_paths().unwrap();
    for expected in 1..=3 {
        let visible = pass.priority_visible_processes(&catalog, true).unwrap();
        for pid in [1, 2, 4] {
            assert!(visible.contains(pid, path));
        }
        for _ in 0..5 {
            assert!(!pass.priority_visible_match(&visible, 2, &catalog[2], path));
        }
        VISIBILITY_READS.with_borrow(|reads| assert_eq!(reads.owner_lookups, [expected, 0]));
    }
    assert!(pass.take_priority_visibility().is_none());
    VERIFIED_PROCESS_PATH_LOOKUP.set(original);
}

#[test]
fn catalog_enrichment_keeps_the_same_owners_verified_before_it() {
    let original = recover_second_owner();
    let mut pass =
        CycleObservations::with_processes(vec![process(1, "a.exe"), process(2, "b.exe")])
            .with_visible_windows(BTreeSet::from([1, 2]));
    let owners = pass.visible_window_process_ids().unwrap();
    {
        let early = pass.processes().unwrap();
        let first = pass.visible_apps_for_owners(&early, owners.clone());
        assert!(first.contains(3, Path::new(r"C:\Apps\a.exe")));
        assert!(!first.contains(4, Path::new(r"C:\Apps\b.exe")));
    }
    VISIBILITY_READS.with_borrow_mut(|reads| reads.recovery_available = true);
    let enriched = pass.processes_with_paths().unwrap();
    let second = pass.visible_apps_for_owners(&enriched, owners);
    assert!(second.contains(3, Path::new(r"C:\Apps\a.exe")));
    assert!(second.contains(4, Path::new(r"C:\Apps\b.exe")));
    assert!(enriched.iter().all(|row| row.image_path.is_none()));
    VISIBILITY_READS.with_borrow(|reads| assert_eq!(reads.owner_lookups, [1, 2]));
    VERIFIED_PROCESS_PATH_LOOKUP.set(original);
}

#[test]
fn observed_generation_change_discards_early_owner_evidence() {
    for sparse in [false, true] {
        let original = recover_second_owner();
        let mut pass = CycleObservations::with_processes(vec![process(1, "a.exe")])
            .with_visible_windows(BTreeSet::from([1]))
            .with_process_path_source(|row| {
                row.creation_time = Some(999);
                row.image_path = Some(Path::new(r"C:\New\a.exe").to_owned());
            });
        let early = pass.processes().unwrap();
        let old = Path::new(r"C:\Apps\a.exe");
        assert!(pass
            .priority_visible_processes(&early, true)
            .unwrap()
            .contains(3, old));
        VISIBILITY_READS.with_borrow_mut(|reads| reads.recovery_available = true);
        if sparse {
            let candidates = pass.processes_for_path_matching(|_| true).unwrap();
            assert_eq!(candidates[0].creation_time, Some(101));
        }
        let catalog = pass.processes_with_paths().unwrap();
        assert_eq!(catalog[0].creation_time, Some(101));
        let visible = pass.priority_visible_processes(&catalog, true).unwrap();
        assert!(visible.contains(1, old));
        assert!(!visible.contains(3, old));
        assert!(!visible.contains(3, Path::new(r"C:\New\a.exe")));
        assert!(pass.take_priority_visibility().is_none());
        VERIFIED_PROCESS_PATH_LOOKUP.set(original);
    }
}
