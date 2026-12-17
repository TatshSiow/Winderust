use super::*;
use crate::cpu_topology::test_selection;
use Role::{Background, Episode, Fallback, Foreground};

fn target(id: u32) -> CpuAllocationTarget {
    CpuAllocationTarget {
        process_id: id,
        process_name: "worker.exe".into(),
        executable_path: format!(r"C:\Apps\{id}\worker.exe"),
        creation_time: 100 + u64::from(id),
        mode: CpuAllocationMode::SoftCpuSets,
        selection: test_selection(1),
    }
}

fn step(generation: &mut Generation, expected: (Role, u32), effective: bool, pending: bool) {
    let (role, target) = generation.next_target().unwrap();
    assert_eq!((role, target.process_id), expected);
    generation.record(role, target.key(), effective, pending);
}

#[test]
fn only_an_effective_background_and_every_foreground_keep_the_zone_claims() {
    for (background, foreground, expected) in [
        (false, false, None),
        (true, false, None),
        (true, true, Some((2, 1))),
    ] {
        let mut generation = Generation::new(
            vec![target(1), target(2)],
            vec![target(3), target(4)],
            vec![target(5)],
            true,
            None,
            false,
        );
        step(&mut generation, (Background, 1), false, false);
        step(&mut generation, (Background, 2), background, false);
        if background {
            step(&mut generation, (Foreground, 3), foreground, false);
            step(&mut generation, (Foreground, 4), true, false);
        }
        if expected.is_none() {
            step(&mut generation, (Fallback, 5), false, false);
        }
        assert!(generation.next_target().is_none());
        let result = generation.finish(false, BTreeSet::new(), &BTreeSet::new());
        assert_eq!(result.zone_counts, expected);
        assert_eq!(result.fallback_count, 0);
        let ids = if expected.is_some() {
            vec![2, 3, 4]
        } else {
            vec![5]
        };
        assert_eq!(
            result
                .active
                .into_iter()
                .map(|key| key.id)
                .collect::<Vec<_>>(),
            ids
        );
    }
}

#[test]
fn episodes_stop_at_pending_cleanup_or_the_accepted_limit_even_on_inventory_failure() {
    let targets = [target(3), target(4)];
    assert_eq!(Generation::episode_targets(&targets, None), None);
    assert_eq!(
        Generation::episode_targets(&targets, Some(1)),
        Some(BTreeSet::from([target(3).key()]))
    );
    for (blocked, pending) in [(true, false), (false, true), (false, false)] {
        let mut generation = Generation::new(
            vec![target(1)],
            vec![target(2)],
            vec![target(3), target(4), target(5)],
            false,
            Some(1),
            blocked,
        );
        if !blocked {
            step(&mut generation, (Episode, 3), false, pending);
            if !pending {
                step(&mut generation, (Episode, 4), true, false);
            }
        }
        assert!(generation.next_target().is_none());
        let result = generation.finish(true, BTreeSet::from([target(5).key()]), &BTreeSet::new());
        let accepted = !blocked && !pending;
        assert_eq!(result.fallback_count, usize::from(accepted));
        assert_eq!(result.active.len(), usize::from(accepted));
        assert_eq!(result.active.contains(&target(4).key()), accepted);
    }
}

#[test]
fn failed_inventory_preserves_desired_targets_except_unresolved_selections() {
    let mut generation = Generation::new(
        vec![target(1)],
        vec![target(2)],
        vec![target(3)],
        true,
        None,
        false,
    );
    step(&mut generation, (Background, 1), false, false);
    step(&mut generation, (Fallback, 3), true, false);
    assert!(generation.next_target().is_none());
    let desired = (1..=3).map(|id| target(id).key()).collect();
    let unresolved = BTreeSet::from([target(1).key()]);
    let result = generation.finish(true, desired, &unresolved);
    assert_eq!(
        result.active,
        BTreeSet::from([target(2).key(), target(3).key()])
    );
}

#[test]
fn retry_uses_completion_time_and_resets_on_changed_evidence() {
    let mut zones = ZoneHistory::default();
    let mut suppression = ExecutionFailureTracker::default();
    let background = [target(1)];
    let foreground = [target(2)];
    let now = Instant::now();
    let no_clock = || -> Instant { panic!("no retry clock should be sampled") };
    assert!(zones.begin(&background, &foreground, &suppression, no_clock));
    zones.degraded(Background);
    zones.rejected(Foreground, true);
    let mut error = Some("zone failed".to_owned());
    assert_eq!(
        zones.finish(true, false, &mut error, || now),
        ZoneAllocationFailure::Degraded
    );
    assert!(!zones.begin(&background, &foreground, &suppression, || now
        + Duration::from_millis(2999)));
    let mut recovered = None;
    assert_eq!(
        zones.finish(false, false, &mut recovered, no_clock),
        ZoneAllocationFailure::Degraded
    );
    assert_eq!(recovered, error);
    let due = now + Duration::from_secs(3);
    assert!(zones.begin(&background, &foreground, &suppression, || due));
    zones.finish(true, false, &mut error, || due);
    let mut replacement = target(1);
    replacement.creation_time += 1;
    suppression.suppress_process_failure(&foreground[0].executable_path);
    assert!(!zones.begin(&[replacement], &foreground, &suppression, no_clock));
    let mut current = Some("catalog unavailable".to_owned());
    zones.finish(false, false, &mut current, no_clock);
    assert_eq!(current.as_deref(), Some("catalog unavailable"));
    suppression.clear();
    assert!(zones.begin(&background, &foreground, &suppression, no_clock));
    assert_eq!(
        zones.finish(true, true, &mut None, no_clock),
        ZoneAllocationFailure::Waiting
    );
}
