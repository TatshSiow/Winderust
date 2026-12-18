//! Exercise the same selection, resource batch and evaluation order as the worker.
use super::*;
use std::cell::Cell;

thread_local! {
    static LOOKUPS: Cell<usize> = const { Cell::new(0) };
}

struct Comparison(Option<bool>);

impl ExecutableIdentity for Comparison {
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        TestIdentity.try_same_name(left, right)
    }
    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        if left != right && TestIdentity.same_path(left, right) {
            self.0
        } else {
            TestIdentity.try_same_path(left, right)
        }
    }
}

fn evidence(comparison: Option<bool>) -> Executables<Comparison> {
    Executables {
        identity: Comparison(comparison),
        verified_path: |_| {
            let count = LOOKUPS.get();
            LOOKUPS.set(count + 1);
            (count == 0).then_some(Cow::Borrowed(Path::new(r"C:\Apps\test.exe")))
        },
    }
}

fn observe(
    policy: &mut ResourceThresholdsPolicy,
    settings: &ResourceThresholdsSettings,
    rows: &[ProcessInfo],
    start: Instant,
    second: u64,
    comparison: Option<bool>,
) -> Vec<ResourceThresholdsEvent> {
    let guard = ProcessGuardSettings::default();
    let plan = policy.prepare(settings, &guard, true).unwrap();
    let inputs = evidence(comparison);
    let candidates = plan.select(rows, 0, |_| false, &inputs);
    let now = start + Duration::from_secs(second);
    let samples: BTreeMap<_, _> = candidates
        .processes()
        .flat_map(|p| {
            let mut values = sample(
                p,
                now,
                Some(if rows.len() == 2 && p.id != rows[0].id {
                    100
                } else {
                    800
                }),
            );
            if p.id == rows[0].id {
                values.get_mut(&p.id).unwrap().cpu.cpu_time_100ns +=
                    second * CPUS as u64 * 8_000_000;
            }
            values
        })
        .collect();
    if rows.len() == 2 && rows[1].image_path.is_none() {
        assert_eq!(
            samples.len(),
            2,
            "both confirmed generations must be sampled"
        );
    }
    policy
        .evaluate_catalog(
            settings,
            candidates,
            Readings {
                samples: &samples,
                total_memory: Some(1000),
                now,
            },
            &inputs,
            cpu_usage,
        )
        .1
}

#[test]
fn joining_generation_needs_a_cpu_baseline_even_if_a_second_lookup_would_fail() {
    LOOKUPS.set(0);
    let mut configured = settings();
    let rule = &mut configured.rules[0];
    rule.cpu.enabled = true;
    rule.cpu.warning.action = ResourceThresholdsAction::Terminate;
    rule.memory.enabled = false;
    let mut policy = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let mut rows = vec![process()];
    for second in 0..=2 {
        assert!(observe(&mut policy, &configured, &rows, start, second, Some(true)).is_empty());
    }
    rows.push(ProcessInfo {
        id: rows[0].id + 1,
        creation_time: Some(20),
        image_path: None,
        ..process()
    });
    let deadline = observe(&mut policy, &configured, &rows, start, 3, Some(true));
    assert!(
        deadline.is_empty(),
        "an incomplete CPU interval emitted {} responses after {} fallback reads",
        deadline.len(),
        LOOKUPS.get()
    );
    assert_eq!(LOOKUPS.get(), 1);
    rows[1].image_path = rows[0].image_path.clone();
    for second in 4..6 {
        assert!(observe(&mut policy, &configured, &rows, start, second, Some(true)).is_empty());
    }
    let events = observe(&mut policy, &configured, &rows, start, 6, Some(true));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].response.action,
        ResourceThresholdsAction::Terminate
    );
    assert_eq!(
        events[0]
            .targets
            .iter()
            .map(|t| (t.id, t.creation_time))
            .collect::<Vec<_>>(),
        [(rows[0].id, 10), (rows[1].id, 20)]
    );
}

#[test]
fn unavailable_path_comparison_cannot_refire_an_active_incident() {
    use ResourceThresholdsAction::{Alert, Restart, Terminate, TrimMemory};
    let mut duplicates = Vec::new();
    for action in [Alert, Restart, Terminate, TrimMemory] {
        let mut configured = settings();
        configured.rules[0].memory.warning.action = action;
        let mut policy = ResourceThresholdsPolicy::default();
        let start = Instant::now();
        let rows = [ProcessInfo {
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        }];
        for second in 0..=9 {
            let comparison = if second == 3 { None } else { Some(true) };
            let events = observe(&mut policy, &configured, &rows, start, second, comparison);
            if second == 2 {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].response.action, action);
            } else if !events.is_empty() {
                duplicates.push((second, action));
            }
        }
    }
    assert!(duplicates.is_empty(), "duplicate responses {duplicates:?}");
}

#[test]
fn comparison_gap_resets_qualification_only_for_its_own_rule() {
    let mut configured = settings();
    configured.rules.push(ResourceThresholdsRule {
        selector: ResourceThresholdsSelector::ExactName {
            executable_name: "test.exe".into(),
        },
        ..configured.rules[0].clone()
    });
    let mut policy = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let rows = [ProcessInfo {
        image_path: Some(r"C:\Apps\TEST.EXE".into()),
        ..process()
    }];
    for second in 0..=8 {
        let comparison = (!(2..=3).contains(&second)).then_some(true);
        let events = observe(&mut policy, &configured, &rows, start, second, comparison);
        let expected = match second {
            2 => Some(1),
            6 => Some(0),
            _ => None,
        };
        assert!(
            events.iter().map(|e| e.rule_index).eq(expected),
            "second {second}"
        );
    }
}

#[test]
fn a_confirmed_mismatch_exit_or_new_generation_retires_the_old_incident() {
    let configured = settings();
    let start = Instant::now();
    for scenario in ["mismatch", "exit", "replacement"] {
        let mut policy = ResourceThresholdsPolicy::default();
        let mut rows = [ProcessInfo {
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        }];
        for second in 0..=9 {
            if scenario == "replacement" && second == 4 {
                rows[0].creation_time = Some(20);
            }
            let comparison = match second {
                3 => None,
                4 if scenario == "mismatch" => Some(false),
                4 if scenario == "replacement" => None,
                _ => Some(true),
            };
            let observed = if scenario == "exit" && second == 4 {
                &[][..]
            } else {
                &rows[..]
            };
            let events = observe(
                &mut policy,
                &configured,
                observed,
                start,
                second,
                comparison,
            );
            assert_eq!(
                events.len(),
                usize::from(second == 2 || second == 7),
                "{scenario} at {second}"
            );
        }
    }
}

#[test]
fn ambiguous_spelling_does_not_split_a_name_incident_or_allow_partial_totals() {
    let mut configured = settings();
    configured.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    let start = Instant::now();
    let mut policy = ResourceThresholdsPolicy::default();
    let mut rows = [
        process(),
        ProcessInfo {
            id: 12,
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        },
    ];
    for second in 0..=14 {
        let comparison =
            (!(2..=3).contains(&second) && !(8..=10).contains(&second)).then_some(true);
        let visible = if (2..=3).contains(&second) {
            &rows[..]
        } else {
            &rows[..1]
        };
        let events = observe(&mut policy, &configured, visible, start, second, comparison);
        assert_eq!(events.len(), usize::from(second == 6), "second {second}");
        if second == 7 {
            rows[0].image_path = Some(r"C:\Apps\TEST.EXE".into());
        }
    }
}

#[test]
fn exact_rules_share_one_lazy_lookup_even_when_it_fails() {
    let mut configured = settings();
    configured
        .rules
        .insert(0, ResourceThresholdsRule::new(r"C:\Other\test.exe".into()));
    let guard = ProcessGuardSettings::default();
    let mut policy = ResourceThresholdsPolicy::default();
    let plan = policy.prepare(&configured, &guard, true).unwrap();
    let inputs = evidence(Some(true));
    let rows = [
        ProcessInfo {
            image_path: None,
            ..process()
        },
        ProcessInfo {
            id: 42,
            name: "unrelated.exe".into(),
            image_path: None,
            ..process()
        },
    ];
    LOOKUPS.set(0);
    for expected in [1, 0] {
        let selected = plan.select(&rows, 0, |_| false, &inputs);
        assert_eq!(selected.processes().count(), expected);
        assert_eq!(LOOKUPS.get(), 2 - expected);
    }
}

#[test]
fn an_uncertain_joiner_blocks_the_exact_group_until_it_qualifies_together() {
    let mut configured = settings();
    configured.rules[0].memory.critical.action = ResourceThresholdsAction::TrimMemory;
    let mut policy = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let rows = [
        process(),
        ProcessInfo {
            id: 12,
            creation_time: Some(20),
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        },
    ];
    for second in 0..=7 {
        let visible = if second < 2 { &rows[..1] } else { &rows[..] };
        let comparison = (!(2..=3).contains(&second)).then_some(true);
        let events = observe(&mut policy, &configured, visible, start, second, comparison);
        assert_eq!(events.len(), usize::from(second == 6), "second {second}");
        if let Some(event) = events.first() {
            assert!(event
                .targets
                .iter()
                .map(|t| (t.id, t.creation_time))
                .eq([(rows[0].id, 10), (12, 20)]));
        }
    }
}

#[test]
fn a_joining_alias_cannot_take_the_incident_when_catalog_order_changes() {
    let mut configured = settings();
    let rule = &mut configured.rules[0];
    rule.selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    rule.memory.critical.action = ResourceThresholdsAction::None;
    let start = Instant::now();
    for swap in [false, true] {
        let mut policy = ResourceThresholdsPolicy::default();
        let mut rows = [
            process(),
            ProcessInfo {
                id: 1,
                creation_time: Some(99),
                image_path: Some(r"C:\Apps\TEST.EXE".into()),
                ..process()
            },
        ];
        if swap {
            rows.swap(0, 1);
        }
        for second in 0..=9 {
            if second == 5 {
                rows.swap(0, 1);
            }
            let comparison = (!(3..=4).contains(&second)).then_some(true);
            let visible = if second < 3 { &rows[..1] } else { &rows[..] };
            let events = observe(&mut policy, &configured, visible, start, second, comparison);
            assert_eq!(
                events.len(),
                usize::from(second == 2),
                "swap {swap} second {second}"
            );
        }
    }
}

#[test]
fn known_exclusions_cannot_block_an_eligible_name_group() {
    let mut configured = settings();
    configured.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    let mut policy = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let rows = [
        process(),
        ProcessInfo {
            id: 0,
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        },
        ProcessInfo {
            id: 1,
            is_critical: Some(true),
            image_path: Some(r"C:\Apps\TEST.EXE".into()),
            ..process()
        },
    ];
    for second in 0..=3 {
        let events = observe(&mut policy, &configured, &rows, start, second, None);
        assert_eq!(events.len(), usize::from(second == 2));
        if let Some(event) = events.first() {
            assert_eq!(event.process_id, Some(rows[0].id));
        }
    }
}

#[test]
fn failed_sibling_sample_keeps_the_survivors_valid_cpu_baseline() {
    let mut configured = settings();
    configured.rules[0].memory.enabled = false;
    configured.rules[0].cpu.enabled = true;
    let mut policy = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let rows = [
        process(),
        ProcessInfo {
            id: 42,
            ..process()
        },
    ];
    for second in 0..=5 {
        let now = start + Duration::from_secs(second);
        let mut samples = sample(&rows[0], now, None);
        samples.get_mut(&rows[0].id).unwrap().cpu.cpu_time_100ns +=
            second * CPUS as u64 * 8_000_000;
        if second == 0 {
            samples.extend(sample(&rows[1], now, None));
        }
        let visible = if second <= 1 { &rows[..] } else { &rows[..1] };
        let (_, events) = policy.evaluate(&configured, visible, &samples, None, now);
        assert_eq!(events.len(), usize::from(second == 4));
    }
}
