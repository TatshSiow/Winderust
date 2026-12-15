use crate::{
    foreground::{process_list::VERIFIED_PROCESS_PATH_LOOKUP, ProcessInfo, ProtectedProcesses},
    runtime::observations::CycleObservations,
};
use std::{cell::RefCell, collections::BTreeSet, path::Path};

#[derive(Default)]
struct VisibilityReads {
    recovery_available: bool,
    enumerations: usize,
    owner_lookups: [usize; 2],
}

thread_local! {
    static VISIBILITY_READS: RefCell<VisibilityReads> = RefCell::default();
}

#[test]
fn trace_shared_visibility_after_owner_path_lookup_recovers() {
    let original_lookup = VERIFIED_PROCESS_PATH_LOOKUP.replace(|owner| {
        assert_eq!(owner.creation_time, Some(100 + u64::from(owner.id)));
        VISIBILITY_READS.with_borrow_mut(|reads| {
            reads.owner_lookups[owner.id as usize - 1] += 1;
            match (owner.id, reads.recovery_available) {
                (1, false) | (2, true) => Some(Path::new(r"C:\Apps").join(&owner.name)),
                _ => None,
            }
        })
    });
    let rows =
        [(1, "a.exe"), (2, "b.exe"), (3, "a.exe"), (4, "b.exe")].map(|(id, app)| ProcessInfo {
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
        });
    let mut pass =
        CycleObservations::with_processes(rows.into()).with_visible_window_source(|| {
            VISIBILITY_READS.with_borrow_mut(|reads| reads.enumerations += 1);
            Some(BTreeSet::from([1, 2]))
        });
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
            eprintln!(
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

    let second = pass.priority_visible_processes(&catalog, true).unwrap();
    // Record the baseline without making the later sibling classifications a contract.
    trace(
        "later consumer",
        &second,
        classify_siblings(&mut pass, &second),
    );
    assert_eq!(direct_owners(&second), [true, true]);

    let fresh = ProtectedProcesses::capture(&catalog, false, None, BTreeSet::from([1, 2]));
    let fresh_siblings = classify_siblings(&mut pass, &fresh);
    trace("uncached capture", &fresh, fresh_siblings);
    assert_eq!(fresh_siblings, [false, true]);
    VERIFIED_PROCESS_PATH_LOOKUP.set(original_lookup);
}
