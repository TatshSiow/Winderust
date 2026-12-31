use super::*;
use crate::{
    config::CpuAllocationRule,
    control::process::{ProcessIdentity, ProcessRecoveryIntent},
    cpu_topology::{test_selection, test_topology},
    platform::windows::cpu_set_inventory::CpuSetRecord,
};
use std::{cell::RefCell, rc::Rc};

#[test]
fn waiting_detail_preserves_capacity_and_only_its_diagnostic() {
    use InstanceBalancingDetail::{
        InsufficientCapacity, WaitingForInstances, WaitingForStableCohort,
    };
    use InstanceBalancingExclusion::{Diagnostic, ExplicitSelection};

    let cohorts = [
        (InsufficientCapacity, "capacity cohort"),
        (WaitingForStableCohort, "stable cohort"),
        (WaitingForInstances, "empty cohort"),
    ];
    for order in [[0, 1, 2], [2, 1, 0]] {
        let mut snapshot = InstanceBalancingSnapshot {
            detail: Some(WaitingForInstances),
            ..Default::default()
        };
        let mut waiting_exclusions = Vec::new();
        for index in order {
            let (detail, process_name) = &cohorts[index];
            snapshot.record_rule_detail(
                detail.clone(),
                vec![
                    ExplicitSelection {
                        process_name: (*process_name).to_owned(),
                        pid: index as u32 + 1,
                    },
                    Diagnostic((*process_name).to_owned()),
                ],
                &mut waiting_exclusions,
            );
        }
        assert_eq!(snapshot.detail, Some(InsufficientCapacity));
        assert_eq!(waiting_exclusions, [Diagnostic("capacity cohort".into())]);
        assert_eq!(snapshot.exclusions.len(), 3);
        assert!(snapshot.exclusions.iter().zip(order).all(|(row, index)| {
            matches!(row, ExplicitSelection { pid, .. } if *pid == index as u32 + 1)
        }));
    }
}

#[test]
fn explicit_cpu_rules_exclude_matching_instances_without_rejecting_unrelated_paths() {
    let explicit_rule = |path: &str| CpuAllocationRule {
        enabled: true,
        selector: path.into(),
        focus_selection: test_selection(1),
        visible_window_selection: test_selection(0),
        background_selection: test_selection(0),
    };
    let mut settings = Settings {
        cpu_sets_soft: CpuAllocationSettings {
            enabled: true,
            rules: vec![explicit_rule(r"C:\Apps\.\other.exe")],
        },
        processor_affinity_hard: CpuAllocationSettings {
            enabled: true,
            rules: vec![],
        },
        ..Default::default()
    };
    let instance = r"C:\Apps\worker.exe";
    let excluded = |settings: &Settings| {
        cpu_allocation::contains_process(&explicit_cpu_allocation_rules(settings, None), instance)
    };
    assert!(!excluded(&settings));

    settings
        .processor_affinity_hard
        .rules
        .push(explicit_rule("C:/Apps/worker.exe"));
    assert!(excluded(&settings));

    settings.processor_affinity_hard.enabled = false;
    assert!(!excluded(&settings));
    settings.cpu_sets_soft.rules.push(explicit_rule(instance));
    assert!(excluded(&settings));
}

#[derive(Default)]
struct State {
    cpu_sets: BTreeMap<u32, Vec<u32>>,
    writes: Vec<(u32, Vec<u32>)>,
    begins: Vec<(u32, Vec<u32>, Vec<u32>)>,
    fail_next_for: Option<u32>,
}

struct Fake(Rc<RefCell<State>>);

struct Intent;

impl ProcessRecoveryIntent for Intent {
    fn commit(self) -> Result<(), String> {
        Ok(())
    }

    fn retain_pending(self, _reason: &str) -> Result<(), String> {
        Ok(())
    }
}

impl CpuAllocationPlatform for Fake {
    type Process = u32;
    type RecoveryIntent = Intent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        _allow_cross_session: bool,
    ) -> Result<(ProcessIdentity, u32), ProcessControlError> {
        if !self.0.borrow().cpu_sets.contains_key(&target.id) {
            return Err(ProcessControlError::ProcessExited);
        }
        Ok((
            ProcessIdentity::new(
                target.id,
                target.name.clone(),
                target.executable_path.clone(),
                target.creation_time,
                None,
            ),
            target.id,
        ))
    }

    fn query_affinity(&mut self, _process: &u32) -> Result<(usize, usize), ProcessControlError> {
        Ok((0b111, 0b111))
    }

    fn validate_group_zero_affinity(&mut self, _process: &u32) -> Result<(), ProcessControlError> {
        Ok(())
    }

    fn query_cpu_sets(&mut self, process: &u32) -> Result<Vec<u32>, ProcessControlError> {
        self.0
            .borrow()
            .cpu_sets
            .get(process)
            .cloned()
            .ok_or(ProcessControlError::ProcessExited)
    }

    fn cpu_set_inventory(&mut self) -> Result<Vec<CpuSetRecord>, ProcessControlError> {
        Ok((0..64)
            .map(|number| CpuSetRecord::Unallocated {
                processor: crate::cpu_topology::ProcessorId { group: 0, number },
                id: 100 + u32::from(number),
            })
            .collect())
    }

    fn begin_affinity_change(
        &mut self,
        _process: &u32,
        _original: usize,
        _expected: usize,
    ) -> Result<Intent, ProcessControlError> {
        panic!("Instance Balancing must not change hard affinity")
    }

    fn begin_cpu_sets_change(
        &mut self,
        process: &u32,
        original: &[u32],
        expected: &[u32],
    ) -> Result<Intent, ProcessControlError> {
        self.0
            .borrow_mut()
            .begins
            .push((*process, original.to_vec(), expected.to_vec()));
        Ok(Intent)
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        false
    }

    fn apply_affinity(
        &mut self,
        _process: &u32,
        _affinity: usize,
    ) -> Result<(), ProcessControlError> {
        panic!("Instance Balancing must preserve hard affinity")
    }

    fn apply_cpu_sets(&mut self, process: &u32, ids: &[u32]) -> Result<(), ProcessControlError> {
        let mut state = self.0.borrow_mut();
        state.writes.push((*process, ids.to_vec()));
        if state.fail_next_for == Some(*process) && !ids.is_empty() {
            state.fail_next_for = None;
            return Err(ProcessControlError::Failed(
                "injected CPU Set failure".into(),
            ));
        }
        *state
            .cpu_sets
            .get_mut(process)
            .ok_or(ProcessControlError::ProcessExited)? = ids.to_vec();
        Ok(())
    }

    fn relinquish_affinity(
        &mut self,
        _identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        Ok(())
    }

    fn relinquish_cpu_sets(
        &mut self,
        _identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        Ok(())
    }
}

#[test]
fn changed_target_evidence_requalifies_without_losing_survivor_order() {
    use crate::config::ProcessGuardSettings;

    let topology = test_topology();
    let first = ProcessControlTarget::automatic(
        1,
        "SearchHost.exe".into(),
        r"C:\Apps\SearchHost.exe".into(),
        10,
    );
    let mut guard = ProcessGuardSettings::default();
    guard.set_enabled("searchhost.exe", false);
    let mut spelling = first.clone();
    spelling.executable_path = r"C:\APPS\SearchHost.exe".into();
    let mut name = first.clone();
    name.name = "searchhost.exe".into();
    let unguarded = first.clone().with_process_guard(&guard);
    assert!(unguarded.guard_disabled());
    let cohort = |target: &ProcessControlTarget, other_id, other_time| {
        let other = ProcessControlTarget::automatic(
            other_id,
            target.name.clone(),
            target.executable_path.clone(),
            other_time,
        );
        Cohort::new(
            [target.clone(), other]
                .into_iter()
                .map(|target| {
                    observed_instance(
                        &target.key(),
                        target,
                        topology.processors().iter().map(|cpu| cpu.id).collect(),
                    )
                })
                .collect(),
        )
    };

    for changed in [spelling, name, unguarded] {
        assert_eq!(changed.key(), first.key());
        let before = cohort(&first, 2, 20);
        let after = cohort(&changed, 2, 20);
        assert_ne!(before, after);
        let mut policy = Policy::default();
        let now = Instant::now();
        let at = |seconds| now + Duration::from_secs(seconds);
        assert_eq!(policy.observe(&topology, &before, now), Ok(None));
        let original = policy.observe(&topology, &before, at(1)).unwrap().unwrap();
        policy.accepted(original.clone(), at(1));
        assert_eq!(policy.observe(&topology, &after, at(6)), Ok(None));
        let confirmed = policy.observe(&topology, &after, at(7)).unwrap().unwrap();
        assert_eq!(confirmed, original);
        let facts = after.instance(&confirmed[0].key).unwrap();
        assert_eq!(facts.name, changed.name);
        assert_eq!(facts.path, changed.executable_path);
        assert_eq!(facts.guard_disabled, changed.guard_disabled());

        // The earlier-created newcomer cannot displace a survivor with the same key.
        let next = cohort(&changed, 3, 5);
        assert_eq!(policy.observe(&topology, &next, at(8)), Ok(None));
        let plan = policy.observe(&topology, &next, at(9)).unwrap().unwrap();
        assert_eq!(plan[0], original[0]);
        assert_eq!(plan[1].key.id, 3);
    }
}

fn fixture_target(id: u32) -> ProcessControlTarget {
    ProcessControlTarget::automatic(
        id,
        "worker.exe".into(),
        "C:/Apps/worker.exe".into(),
        100 + u64::from(id),
    )
}

fn fixture() -> (
    CpuAllocationCoordinator<Fake>,
    Rc<RefCell<State>>,
    Vec<Assignment>,
) {
    let state = Rc::new(RefCell::new(State {
        cpu_sets: (1..=3).map(|id| (id, Vec::new())).collect(),
        ..Default::default()
    }));
    let assignments = (1..=3)
        .map(|id| Assignment {
            key: fixture_target(id).key(),
            selection: test_selection(1 << (id - 1)),
        })
        .collect();
    (
        CpuAllocationCoordinator::with_platform(Fake(Rc::clone(&state))),
        state,
        assignments,
    )
}

#[test]
fn a_partial_apply_stops_the_group_and_release_restores_original_defaults() {
    let (mut coordinator, state, assignments) = fixture();
    state.borrow_mut().fail_next_for = Some(2);
    let mut authorized = Vec::new();
    let error = apply_plan(
        &mut coordinator,
        &mut CpuSetInventory::default(),
        &test_topology(),
        &assignments,
        1,
        false,
        |key| {
            authorized.push(key.id);
            Ok(fixture_target(key.id))
        },
    )
    .unwrap_err();
    assert_eq!(error.outcome, ActionLogResult::Failed);
    assert!(error.reason.contains("injected CPU Set failure"));
    assert_eq!(authorized, [1, 2]);
    assert_eq!(state.borrow().cpu_sets[&1], [100]);
    assert!(state.borrow().writes.iter().all(|(id, _)| *id != 3));
    assert!(state
        .borrow()
        .begins
        .iter()
        .any(|(id, original, expected)| *id == 1 && original.is_empty() && expected == &[100]));

    assert_eq!(
        release(
            &Runtime::default(),
            &mut coordinator,
            &mut ActionLog::default()
        ),
        None
    );
    assert!(state.borrow().cpu_sets.values().all(Vec::is_empty));
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn a_reused_pid_or_different_image_cannot_receive_an_old_share() {
    let (mut coordinator, state, assignments) = fixture();
    let mut reused = fixture_target(1);
    reused.creation_time += 1;
    let mut different_image = fixture_target(1);
    different_image.executable_path = "C:/Other/worker.exe".into();

    for changed in [reused, different_image] {
        let error = apply_plan(
            &mut coordinator,
            &mut CpuSetInventory::default(),
            &test_topology(),
            &assignments,
            1,
            false,
            |_| Ok(changed.clone()),
        )
        .unwrap_err();
        assert_eq!(error.outcome, ActionLogResult::Skipped);
        assert!(state.borrow().begins.is_empty());
        assert!(state.borrow().writes.is_empty());
        assert!(!coordinator.has_managed_state());
    }
}

#[test]
fn revoking_context_mid_group_stops_before_the_next_native_change() {
    let (mut coordinator, state, assignments) = fixture();
    let error = apply_plan(
        &mut coordinator,
        &mut CpuSetInventory::default(),
        &test_topology(),
        &assignments,
        1,
        false,
        |key| {
            if key.id == 1 {
                Ok(fixture_target(key.id))
            } else {
                Err("context revoked".into())
            }
        },
    )
    .unwrap_err();
    assert_eq!(error.outcome, ActionLogResult::Skipped);
    assert_eq!(error.reason, "context revoked");
    assert_eq!(state.borrow().writes, [(1, vec![100])]);
    assert_eq!(
        release(
            &Runtime::default(),
            &mut coordinator,
            &mut ActionLog::default()
        ),
        None
    );
    assert_eq!(state.borrow().writes, [(1, vec![100]), (1, vec![])]);
    assert!(state.borrow().cpu_sets.values().all(Vec::is_empty));
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn a_shadowing_explicit_owner_is_not_accepted_or_removed_by_group_cleanup() {
    let (mut coordinator, state, assignments) = fixture();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            CpuAllocationClaim {
                target: fixture_target(assignments[1].key.id),
                owner: ControlOwner::CpuSetsSoft,
                request: CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b110),
                },
                balancing_generation: None,
            },
            false,
        )
        .unwrap();
    state.borrow_mut().writes.clear();
    assert!(apply_plan(
        &mut coordinator,
        &mut CpuSetInventory::default(),
        &test_topology(),
        &assignments,
        1,
        false,
        |key| Ok(fixture_target(key.id)),
    )
    .is_err());
    assert!(state.borrow().writes.iter().all(|(id, _)| *id == 1));
    assert_eq!(
        release(
            &Runtime::default(),
            &mut coordinator,
            &mut ActionLog::default()
        ),
        None
    );
    assert!(state.borrow().cpu_sets[&1].is_empty());
    assert_eq!(state.borrow().cpu_sets[&2], [101, 102]);
    assert!(state.borrow().cpu_sets[&3].is_empty());

    assert!(coordinator
        .release_all_policy(ControlOwner::CpuSetsSoft)
        .failures
        .is_empty());
    assert!(state.borrow().cpu_sets.values().all(Vec::is_empty));
    assert!(!coordinator.has_pending_reconciliation());
}
