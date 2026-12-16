use crate::{
    action_log::{ActionLog, ActionLogFeature},
    cpu_topology::{test_selection, test_topology},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use super::*;

mod adaptive;
mod instance_balancing;

#[derive(Clone)]
struct FakeProcessState {
    identity: ProcessIdentity,
    affinity: usize,
    system_affinity: usize,
    cpu_sets: Vec<u32>,
}

#[derive(Default)]
struct FakeState {
    exit_on_apply: bool,
    deny_open: bool,
    open_failures: VecDeque<ProcessControlError>,
    denied_processes: BTreeSet<u32>,
    processes: BTreeMap<u32, FakeProcessState>,
    events: Vec<String>,
    reject_disallowed_cross_session_open: bool,
    open_cross_session_flags: Vec<bool>,
    affinity_apply_failures_remaining: usize,
    affinity_recovery_blocked: bool,
    next_affinity_error: Option<ProcessControlError>,
    fail_next_cpu_sets_apply: bool,
    fail_inventory: bool,
    cpu_set_entries: Option<Vec<CpuSetRecord>>,
    reject_group_zero_affinity: bool,
    reject_begin: bool,
    helper_exited: bool,
    fail_next_commit: bool,
    ignore_next_apply: bool,
    next_affinity_readback: Option<usize>,
    next_cpu_sets_readback: Option<Vec<u32>>,
    fail_next_affinity_relinquish: bool,
    fail_next_cpu_sets_relinquish: bool,
    affinity_query_failures: VecDeque<bool>,
    cpu_sets_query_failures: VecDeque<bool>,
}

#[derive(Clone, Default)]
struct FakePlatform {
    state: Rc<RefCell<FakeState>>,
}

struct FakeIntent {
    state: Rc<RefCell<FakeState>>,
    fail: bool,
}

impl ProcessRecoveryIntent for FakeIntent {
    fn commit(self) -> Result<(), String> {
        if self.fail {
            Err("injected commit failure".to_owned())
        } else {
            self.state.borrow_mut().events.push("commit".to_owned());
            Ok(())
        }
    }

    fn retain_pending(self, _reason: &str) -> Result<(), String> {
        self.state
            .borrow_mut()
            .events
            .push("retain-pending".to_owned());
        Ok(())
    }
}

impl CpuAllocationPlatform for FakePlatform {
    type Process = u32;
    type RecoveryIntent = FakeIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        if let Some(error) = state.open_failures.pop_front() {
            return Err(error);
        }
        if state.deny_open || state.denied_processes.contains(&target.key().id) {
            return Err(ProcessControlError::AccessDenied("open denied".into()));
        }
        state
            .open_cross_session_flags
            .push(allow_cross_session_process_control);
        if state.reject_disallowed_cross_session_open && !allow_cross_session_process_control {
            return Err(ProcessControlError::AccessDenied(
                "injected cross-session denial".to_owned(),
            ));
        }
        let Some(process) = state.processes.get(&target.id) else {
            return Err(ProcessControlError::ProcessExited);
        };
        if process.identity.creation_time != target.creation_time
            || !crate::foreground::same_executable_path(
                &process.identity.executable_path,
                &target.executable_path,
            )
        {
            return Err(ProcessControlError::ProcessExited);
        }
        Ok((process.identity.clone(), target.id))
    }

    fn query_affinity(
        &mut self,
        process: &Self::Process,
    ) -> Result<(usize, usize), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        if state.affinity_query_failures.pop_front() == Some(true) {
            return Err(ProcessControlError::Failed(
                "injected affinity read failure".to_owned(),
            ));
        }
        let process = state
            .processes
            .get(process)
            .ok_or(ProcessControlError::ProcessExited)?;
        Ok((process.affinity, process.system_affinity))
    }

    fn validate_group_zero_affinity(
        &mut self,
        _process: &Self::Process,
    ) -> Result<(), ProcessControlError> {
        if self.state.borrow().reject_group_zero_affinity {
            Err(ProcessControlError::Failed(
                "target processor group is unsupported".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn query_cpu_sets(&mut self, process: &Self::Process) -> Result<Vec<u32>, ProcessControlError> {
        let mut state = self.state.borrow_mut();
        if state.cpu_sets_query_failures.pop_front() == Some(true) {
            return Err(ProcessControlError::Failed(
                "injected CPU Sets read failure".to_owned(),
            ));
        }
        state
            .processes
            .get(process)
            .map(|process| process.cpu_sets.clone())
            .ok_or(ProcessControlError::ProcessExited)
    }

    fn cpu_set_inventory(&mut self) -> Result<Vec<CpuSetRecord>, ProcessControlError> {
        self.state
            .borrow_mut()
            .events
            .push("cpu-set-inventory".into());
        if self.state.borrow().fail_inventory {
            return Err(ProcessControlError::Failed(
                "CPU Set discovery failed".into(),
            ));
        }
        if let Some(entries) = &self.state.borrow().cpu_set_entries {
            return Ok(entries.clone());
        }
        Ok((0..64u8)
            .map(|number| CpuSetRecord::Unallocated {
                processor: ProcessorId { group: 0, number },
                id: 100 + u32::from(number),
            })
            .collect())
    }

    fn begin_affinity_change(
        &mut self,
        _process: &Self::Process,
        original: usize,
        expected: usize,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        let mut state = self.state.borrow_mut();
        state
            .events
            .push(format!("begin-affinity:{original:#x}->{expected:#x}"));
        if state.reject_begin {
            return Err(ProcessControlError::Failed(
                "injected Begin failure".to_owned(),
            ));
        }
        if state.affinity_recovery_blocked {
            return Err(ProcessControlError::Recovery(
                crate::action_log::MUTATION_RECOVERY_BLOCKED.into(),
            ));
        }
        let fail = std::mem::take(&mut state.fail_next_commit);
        Ok(FakeIntent {
            state: Rc::clone(&self.state),
            fail,
        })
    }

    fn begin_cpu_sets_change(
        &mut self,
        _process: &Self::Process,
        original: &[u32],
        expected: &[u32],
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        let mut state = self.state.borrow_mut();
        state
            .events
            .push(format!("begin-cpu-sets:{original:?}->{expected:?}"));
        if state.reject_begin {
            return Err(ProcessControlError::Failed(
                "injected Begin failure".to_owned(),
            ));
        }
        let fail = std::mem::take(&mut state.fail_next_commit);
        Ok(FakeIntent {
            state: Rc::clone(&self.state),
            fail,
        })
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        self.state.borrow().helper_exited
    }

    fn apply_affinity(
        &mut self,
        process: &Self::Process,
        affinity: usize,
    ) -> Result<(), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        if std::mem::take(&mut state.exit_on_apply) {
            state.processes.remove(process);
            state.deny_open = true;
            return Err(ProcessControlError::ProcessExited);
        }

        state.events.push(format!("apply-affinity:{affinity:#x}"));
        if std::mem::take(&mut state.ignore_next_apply) {
            return Ok(());
        }
        if let Some(error) = state.next_affinity_error.take() {
            return Err(error);
        }
        if state.affinity_apply_failures_remaining > 0 {
            state.affinity_apply_failures_remaining -= 1;
            return Err(ProcessControlError::Failed(
                "injected affinity apply failure".to_owned(),
            ));
        }
        let affinity = state.next_affinity_readback.take().unwrap_or(affinity);
        state
            .processes
            .get_mut(process)
            .ok_or(ProcessControlError::ProcessExited)?
            .affinity = affinity;
        Ok(())
    }

    fn apply_cpu_sets(
        &mut self,
        process: &Self::Process,
        ids: &[u32],
    ) -> Result<(), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        if std::mem::take(&mut state.exit_on_apply) {
            state.processes.remove(process);
            state.deny_open = true;
            return Err(ProcessControlError::ProcessExited);
        }

        state.events.push(format!("apply-cpu-sets:{ids:?}"));
        if std::mem::take(&mut state.ignore_next_apply) {
            return Ok(());
        }
        if std::mem::take(&mut state.fail_next_cpu_sets_apply) {
            return Err(ProcessControlError::Failed(
                "injected CPU Sets apply failure".to_owned(),
            ));
        }
        let ids = state
            .next_cpu_sets_readback
            .take()
            .unwrap_or_else(|| ids.to_vec());
        state
            .processes
            .get_mut(process)
            .ok_or(ProcessControlError::ProcessExited)?
            .cpu_sets = ids;
        Ok(())
    }

    fn relinquish_affinity(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        state
            .events
            .push(format!("forget-affinity:{}", identity.creation_time));
        if state.helper_exited || std::mem::take(&mut state.fail_next_affinity_relinquish) {
            return Err(ProcessControlError::Failed(
                "injected affinity relinquish failure".to_owned(),
            ));
        }
        Ok(())
    }

    fn relinquish_cpu_sets(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        let mut state = self.state.borrow_mut();
        state
            .events
            .push(format!("forget-cpu-sets:{}", identity.creation_time));
        if state.helper_exited || std::mem::take(&mut state.fail_next_cpu_sets_relinquish) {
            return Err(ProcessControlError::Failed(
                "injected CPU Sets relinquish failure".to_owned(),
            ));
        }
        Ok(())
    }
}

fn identity(id: u32, creation_time: u64) -> ProcessIdentity {
    ProcessIdentity::new(
        id,
        "worker.exe".to_owned(),
        PathBuf::from(r"C:\Apps\worker.exe"),
        creation_time,
        Some(1),
    )
}

fn target(id: u32, creation_time: u64) -> ProcessControlTarget {
    ProcessControlTarget::automatic(
        id,
        "worker.exe".to_owned(),
        PathBuf::from(r"C:\Apps\worker.exe"),
        creation_time,
    )
}

fn coordinator() -> CpuAllocationCoordinator<FakePlatform> {
    let platform = FakePlatform::default();
    platform.state.borrow_mut().processes.insert(
        42,
        FakeProcessState {
            identity: identity(42, 7),
            affinity: 0b1111,
            system_affinity: 0b1111,
            cpu_sets: Vec::new(),
        },
    );
    CpuAllocationCoordinator::with_platform(platform)
}

fn multi_group_topology() -> CpuTopology {
    use crate::cpu_topology::{LogicalProcessor, ProcessorGroup};

    let original = test_topology();
    let mut processors = original.processors().to_vec();
    for number in [0, 63] {
        let id = ProcessorId { group: 1, number };
        processors.push(LogicalProcessor {
            id,
            core: id,
            efficiency_class: 0,
        });
    }
    let mut groups = original.groups().to_vec();
    groups.push(ProcessorGroup {
        number: 1,
        active_mask: 1 | (1_u64 << 63),
    });
    CpuTopology::new(processors, groups, Vec::new(), Vec::new()).unwrap()
}

#[test]
fn multi_group_soft_selection_hands_off_and_restores_exact_baselines() {
    let topology = multi_group_topology();
    let members = vec![
        ProcessorId {
            group: 0,
            number: 0,
        },
        ProcessorId {
            group: 1,
            number: 0,
        },
        ProcessorId {
            group: 1,
            number: 63,
        },
    ];
    let mut coordinator = coordinator();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.processes.get_mut(&42).unwrap().cpu_sets = vec![88, 89];
        state.cpu_set_entries = Some(vec![
            CpuSetRecord::Unallocated {
                processor: members[2],
                id: 963,
            },
            CpuSetRecord::Unallocated {
                processor: members[0],
                id: 100,
            },
            CpuSetRecord::Unallocated {
                processor: members[1],
                id: 900,
            },
        ]);
        state.reject_group_zero_affinity = true;
    }
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: CpuSelection::bind(&topology, members).unwrap(),
                },
                7,
            ),
            true,
        )
        .unwrap();
    assert_eq!(process_state(&coordinator).cpu_sets, vec![100, 900, 963]);
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
        1
    );
    assert_eq!(
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&topology),
                claim(
                    ControlOwner::ProcessorAffinityHard,
                    CpuAllocationRequest::HardAffinity {
                        selection: CpuSelection::from_group_zero_mask(&topology, 3).unwrap(),
                    },
                    7
                ),
                true,
            )
            .unwrap(),
        CpuAllocationApplyOutcome::Shadowed
    );

    coordinator
        .platform
        .state
        .borrow_mut()
        .reject_group_zero_affinity = false;
    let release = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(release.failures.is_empty());
    let handoff = coordinator.reconcile_pending(Ok(&topology), true, false);
    assert!(handoff.failures.is_empty());
    assert_eq!(handoff.applications.len(), 1);
    assert_eq!(
        handoff.applications[0].owner,
        ControlOwner::ProcessorAffinityHard
    );
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
        0
    );
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::ProcessorAffinityHard),
        1
    );
    assert_eq!(process_state(&coordinator).cpu_sets, vec![88, 89]);
    assert_eq!(process_state(&coordinator).affinity, 3);
    coordinator.shutdown().unwrap();
    assert_eq!(process_state(&coordinator).cpu_sets, vec![88, 89]);
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
}

#[test]
fn missing_group_mapping_does_not_release_or_partially_apply_existing_allocation() {
    let topology = multi_group_topology();
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: CpuSelection::from_group_zero_mask(&topology, 3).unwrap(),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().events.clear();
    let members = vec![
        ProcessorId {
            group: 0,
            number: 0,
        },
        ProcessorId {
            group: 1,
            number: 0,
        },
    ];
    assert!(matches!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: CpuSelection::bind(&topology, members.clone()).unwrap(),
                },
                7
            ),
            true,
        ),
        Err(CpuAllocationApplyError::Discovery(_))
    ));
    assert_eq!(process_state(&coordinator).affinity, 3);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
    assert_eq!(
        coordinator.platform.state.borrow().events,
        vec!["cpu-set-inventory"]
    );

    assert!(matches!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: CpuSelection::bind(&topology, members.clone()).unwrap(),
                },
                7
            ),
            true,
        ),
        Err(CpuAllocationApplyError::Topology(_))
    ));
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    coordinator.platform.state.borrow_mut().events.clear();
    assert!(matches!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::SoftCpuSets {
                    selection: CpuSelection::bind(&topology, members).unwrap(),
                },
                7,
            ),
            true,
        ),
        Err(CpuAllocationApplyError::Topology(_))
    ));
    assert!(coordinator.platform.state.borrow().events.is_empty());
}

fn claim(
    owner: ControlOwner,
    request: CpuAllocationRequest,
    creation_time: u64,
) -> CpuAllocationClaim {
    claim_for(42, owner, request, creation_time)
}

fn claim_for(
    process_id: u32,
    owner: ControlOwner,
    request: CpuAllocationRequest,
    creation_time: u64,
) -> CpuAllocationClaim {
    CpuAllocationClaim {
        target: target(process_id, creation_time),
        owner,
        request,
        balancing_generation: None,
    }
}

fn process_state(coordinator: &CpuAllocationCoordinator<FakePlatform>) -> FakeProcessState {
    coordinator
        .platform
        .state
        .borrow()
        .processes
        .get(&42)
        .cloned()
        .expect("fake process should exist")
}

fn allocation_target(id: u32, mask: u64, hard: bool) -> crate::cpu_allocation::CpuAllocationTarget {
    crate::cpu_allocation::CpuAllocationTarget {
        process_id: id,
        process_name: "worker.exe".into(),
        executable_path: r"C:\Apps\worker.exe".into(),
        creation_time: 7,
        selection: test_selection(mask),
        mode: if hard {
            crate::cpu_allocation::CpuAllocationMode::HardAffinity
        } else {
            crate::cpu_allocation::CpuAllocationMode::SoftCpuSets
        },
    }
}

#[test]
fn guarded_soft_and_hard_affinity_retry_a_new_instance_after_access_denial() {
    use crate::{config::ProcessGuardSettings, cpu_allocation::CpuAllocationManager};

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
        let mut coordinator = coordinator();
        let name = "searchhost.exe";
        let path = Path::new(r"C:\Windows\SystemApps\SearchPackage").join(name);
        let set_instance =
            |coordinator: &mut CpuAllocationCoordinator<FakePlatform>, creation, deny| {
                let mut state = coordinator.platform.state.borrow_mut();
                state.deny_open = deny;
                state.processes.get_mut(&42).unwrap().identity =
                    ProcessIdentity::new(42, name.into(), path.clone(), creation, Some(1));
            };
        let topology = test_topology();
        let mut manager = CpuAllocationManager::with_action_log_feature(feature);
        let mut log = ActionLog::default();
        let mut process_guard = ProcessGuardSettings::default();
        process_guard.set_enabled(name, false);
        let mut update = |coordinator: &mut CpuAllocationCoordinator<FakePlatform>,
                          creation_time| {
            let mut target = allocation_target(42, 3, hard);
            target.process_name = name.into();
            target.executable_path = path.to_str().unwrap().into();
            target.creation_time = creation_time;
            manager
                .reconcile_targets(
                    coordinator,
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

        set_instance(&mut coordinator, 7, true);
        for _ in 0..2 {
            let snapshot = update(&mut coordinator, 7);
            assert_eq!(snapshot.last_error.as_deref(), Some("open denied"));
            assert!(snapshot.auto_excluded_processes.is_empty());
        }
        set_instance(&mut coordinator, 8, false);
        assert_eq!(update(&mut coordinator, 8).last_error, None);
        let active = process_state(&coordinator);
        if hard {
            assert_eq!(active.affinity, 3);
        } else {
            assert_eq!(active.cpu_sets, vec![100, 101]);
        }

        manager.reconcile_empty_generation(&mut coordinator, owner, 1, &mut log);
        assert_eq!(process_state(&coordinator).affinity, 15);
        assert!(process_state(&coordinator).cpu_sets.is_empty());
    }
}

#[test]
fn episode_placement_admits_a_real_restriction_past_an_external_matching_mask() {
    use crate::cpu_allocation::CpuAllocationManager;

    let mut coordinator = coordinator();
    let mut second = process_state(&coordinator);
    second.identity = identity(43, 7);
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.processes.get_mut(&42).unwrap().affinity = 3;
        state.processes.insert(43, second);
    }
    let topology = test_topology();
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut log = ActionLog::default();
    let generation = manager.reconcile_targets(
        &mut coordinator,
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
        coordinator
            .adaptive_episode_placement_processes()
            .map(|process| process.id)
            .collect::<Vec<_>>(),
        [43]
    );
    manager.reconcile_empty_generation(&mut coordinator, ControlOwner::AdaptiveEngine, 2, &mut log);
    let state = coordinator.platform.state.borrow();
    assert_eq!(state.processes[&42].affinity, 3);
    assert_eq!(state.processes[&43].affinity, 15);
}

#[test]
fn episode_placement_needs_fresh_qualification_after_higher_owner_releases() {
    let mut coordinator = coordinator();
    let topology = test_topology();
    let mut inventory = CpuSetInventory::default();
    let episode = claim(
        ControlOwner::AdaptiveEngine,
        CpuAllocationRequest::HardAffinity {
            selection: test_selection(3),
        },
        7,
    );
    assert_eq!(
        coordinator
            .apply_adaptive_episode_claim(&mut inventory, Ok(&topology), episode.clone(), true)
            .unwrap(),
        CpuAllocationApplyOutcome::Applied
    );
    assert_eq!(process_state(&coordinator).affinity, 3);
    coordinator
        .apply_policy_claim(
            &mut inventory,
            Ok(&topology),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(12),
                },
                7,
            ),
            true,
        )
        .unwrap();
    assert!(coordinator
        .adaptive_episode_placement_processes()
        .next()
        .is_none());
    assert_eq!(
        coordinator
            .apply_adaptive_episode_claim(&mut inventory, Ok(&topology), episode, true)
            .unwrap(),
        CpuAllocationApplyOutcome::Shadowed
    );
    coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    let summary = coordinator.reconcile_pending(Ok(&topology), true, true);
    assert!(summary.applications.is_empty());
    assert!(coordinator
        .adaptive_episode_placement_processes()
        .next()
        .is_none());
    assert_eq!(process_state(&coordinator).affinity, 15);
}

fn changed_topology() -> CpuTopology {
    let original = test_topology();
    let mut processors = original.processors().to_vec();
    processors[0].efficiency_class = 1;
    CpuTopology::new(
        processors,
        original.groups().to_vec(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn stale_selection_restores_its_allocation_without_suppressing_apps_or_releasing_valid_owners() {
    use crate::cpu_allocation::CpuAllocationManager;
    let mut coordinator = coordinator();
    let changed = changed_topology();
    let mut second = process_state(&coordinator);
    second.identity = identity(43, 7);
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .insert(43, second);
    coordinator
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
    coordinator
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
            &mut coordinator,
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
        assert!(process_state(&coordinator).cpu_sets.is_empty());
        assert_eq!(
            coordinator.platform.state.borrow().processes[&43].affinity,
            3
        );
    }
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
        0
    );
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::ProcessorAffinityHard),
        1
    );
}

#[test]
fn unavailable_topology_cancels_a_handoff_and_retries_restoration_without_discovery() {
    let mut coordinator = coordinator();
    for (owner, request) in [
        (
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(3),
            },
        ),
        (
            ControlOwner::AdaptiveEngine,
            CpuAllocationRequest::SoftCpuSets {
                selection: test_selection(1),
            },
        ),
    ] {
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(owner, request, 7),
                true,
            )
            .unwrap();
    }
    coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    coordinator
        .platform
        .state
        .borrow_mut()
        .affinity_apply_failures_remaining = 1;
    let failed = coordinator.reconcile_pending(Err("topology unavailable"), true, false);
    assert!(failed.applications.is_empty());
    assert!(!failed.failures.is_empty());
    assert!(coordinator.has_pending_release_retry());
    assert_eq!(process_state(&coordinator).affinity, 3);
    assert!(coordinator.claims.values().all(BTreeMap::is_empty));

    let retry = coordinator.reconcile_pending(Err("topology unavailable"), true, true);
    assert!(retry.applications.is_empty());
    assert!(retry.releases.failures.is_empty());
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert!(!coordinator.has_managed_state());
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn an_invalid_lower_claim_does_not_release_a_valid_higher_allocation() {
    let mut coordinator = coordinator();
    coordinator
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
    let changed = changed_topology();
    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::AdaptiveEngine,
            CpuAllocationRequest::HardAffinity {
                selection: CpuSelection::from_group_zero_mask(&changed, 3).unwrap(),
            },
            7,
        ),
        true,
    );
    assert!(matches!(result, Err(CpuAllocationApplyError::Topology(_))));
    assert_eq!(process_state(&coordinator).cpu_sets, vec![100]);
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
        1
    );
}

#[test]
fn disabling_adaptive_allocation_preserves_an_explicit_cpu_owner() {
    use crate::cpu_allocation::CpuAllocationManager;
    let mut coordinator = coordinator();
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
        coordinator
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
    let result = manager.clear_discovered_targets(
        &mut coordinator,
        ControlOwner::AdaptiveEngine,
        "Adaptive Engine disabled.",
        &mut ActionLog::default(),
    );
    assert_eq!(result.failed_processes, 0);
    assert!(result.last_error.is_none());
    assert_eq!(process_state(&coordinator).cpu_sets, vec![100]);
    assert_eq!(
        coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
        1
    );
    assert!(coordinator.claims[&ControlOwner::AdaptiveEngine].is_empty());
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn unsupported_hard_group_does_not_release_the_previous_soft_assignment() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.events.clear();
        state.reject_group_zero_affinity = true;
    }
    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0110),
            },
            7,
        ),
        true,
    );
    assert!(matches!(result, Err(CpuAllocationApplyError::Target(_))));
    assert_eq!(process_state(&coordinator).cpu_sets, vec![101]);
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(coordinator.managed_cpu_sets.len(), 1);
    assert!(coordinator.platform.state.borrow().events.is_empty());
}

#[test]
fn hard_group_acquisition_guard_does_not_block_release_or_shutdown() {
    for shutdown in [false, true] {
        let mut coordinator = coordinator();
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(
                    ControlOwner::ProcessorAffinityHard,
                    CpuAllocationRequest::HardAffinity {
                        selection: test_selection(0b0011),
                    },
                    7,
                ),
                true,
            )
            .unwrap();
        coordinator
            .platform
            .state
            .borrow_mut()
            .reject_group_zero_affinity = true;
        if shutdown {
            coordinator.shutdown().unwrap();
        } else {
            let release = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
            assert!(release.failures.is_empty());
        }
        assert_eq!(process_state(&coordinator).affinity, 0b1111);
        assert!(!coordinator.has_managed_state());
    }
}

#[test]
fn missing_soft_processors_do_not_shrink_a_selection_or_release_hard_affinity() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.events.clear();
        state.cpu_set_entries = Some(vec![CpuSetRecord::Unallocated {
            processor: ProcessorId {
                group: 0,
                number: 0,
            },
            id: 100,
        }]);
    }
    let mut inventory = CpuSetInventory::default();
    let mut soft = claim(
        ControlOwner::CpuSetsSoft,
        CpuAllocationRequest::SoftCpuSets {
            selection: test_selection(0b0011),
        },
        7,
    );
    assert!(matches!(
        coordinator.apply_policy_claim(&mut inventory, Ok(&test_topology()), soft.clone(), true),
        Err(CpuAllocationApplyError::Discovery(_))
    ));
    assert!(!inventory.failed());
    assert_eq!(process_state(&coordinator).affinity, 0b0011);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
    assert_eq!(
        coordinator.platform.state.borrow().events,
        vec!["cpu-set-inventory"]
    );

    soft.request = CpuAllocationRequest::SoftCpuSets {
        selection: test_selection(0b0001),
    };
    coordinator
        .apply_policy_claim(&mut inventory, Ok(&test_topology()), soft, true)
        .unwrap();
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(process_state(&coordinator).cpu_sets, vec![100]);
    assert!(inventory
        .ids(&mut coordinator.platform, &[])
        .unwrap()
        .is_empty());
}

#[test]
fn soft_inventory_retains_allocation_facts_without_changing_existing_claim_policy() {
    let processors = [
        ProcessorId {
            group: 0,
            number: 0,
        },
        ProcessorId {
            group: 0,
            number: 1,
        },
    ];
    let entries = vec![
        CpuSetRecord::Unallocated {
            processor: processors[0],
            id: 100,
        },
        CpuSetRecord::Allocated {
            processor: processors[1],
            id: 101,
        },
    ];
    for owner in [ControlOwner::CpuSetsSoft, ControlOwner::AdaptiveEngine] {
        let mut coordinator = coordinator();
        coordinator.platform.state.borrow_mut().cpu_set_entries = Some(entries.clone());
        let mut inventory = CpuSetInventory::default();
        assert_eq!(
            inventory
                .ids(&mut coordinator.platform, &processors)
                .unwrap(),
            vec![100, 101]
        );
        coordinator.platform.state.borrow_mut().fail_inventory = true;
        coordinator
            .apply_policy_claim(
                &mut inventory,
                Ok(&test_topology()),
                claim(
                    owner,
                    CpuAllocationRequest::SoftCpuSets {
                        selection: test_selection(3),
                    },
                    7,
                ),
                true,
            )
            .unwrap();
        assert_eq!(process_state(&coordinator).cpu_sets, vec![100, 101]);
        assert_eq!(
            inventory.result.as_ref().unwrap().as_ref().unwrap(),
            &entries
                .iter()
                .map(|entry| (entry.processor(), *entry))
                .collect::<BTreeMap<_, _>>()
        );
        assert_eq!(
            coordinator
                .platform
                .state
                .borrow()
                .events
                .iter()
                .filter(|event| *event == "cpu-set-inventory")
                .count(),
            1
        );
    }
}

#[test]
fn invalid_soft_inventory_is_cached_before_any_mode_switch() {
    for entries in [
        vec![
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 0,
                    number: 0,
                },
                id: 100,
            },
            CpuSetRecord::Allocated {
                processor: ProcessorId {
                    group: 0,
                    number: 0,
                },
                id: 101,
            },
        ],
        vec![
            CpuSetRecord::Unallocated {
                processor: ProcessorId {
                    group: 0,
                    number: 0,
                },
                id: 100,
            },
            CpuSetRecord::Allocated {
                processor: ProcessorId {
                    group: 1,
                    number: 0,
                },
                id: 100,
            },
        ],
        vec![CpuSetRecord::Allocated {
            processor: ProcessorId {
                group: 1,
                number: 64,
            },
            id: 100,
        }],
    ] {
        let mut coordinator = coordinator();
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(
                    ControlOwner::AdaptiveEngine,
                    CpuAllocationRequest::HardAffinity {
                        selection: test_selection(0b0011),
                    },
                    7,
                ),
                true,
            )
            .unwrap();
        {
            let mut state = coordinator.platform.state.borrow_mut();
            state.events.clear();
            state.cpu_set_entries = Some(entries);
        }
        let mut inventory = CpuSetInventory::default();
        assert!(matches!(
            coordinator.apply_policy_claim(
                &mut inventory,
                Ok(&test_topology()),
                claim(
                    ControlOwner::CpuSetsSoft,
                    CpuAllocationRequest::SoftCpuSets {
                        selection: test_selection(1),
                    },
                    7,
                ),
                true,
            ),
            Err(CpuAllocationApplyError::Discovery(_))
        ));
        assert!(inventory.failed());
        coordinator.platform.state.borrow_mut().cpu_set_entries = None;
        assert!(inventory
            .ids(
                &mut coordinator.platform,
                &[ProcessorId {
                    group: 0,
                    number: 0
                }]
            )
            .is_err());
        assert_eq!(process_state(&coordinator).affinity, 0b0011);
        assert!(process_state(&coordinator).cpu_sets.is_empty());
        assert_eq!(
            coordinator.platform.state.borrow().events,
            vec!["cpu-set-inventory"]
        );
    }
}

#[test]
fn pending_handoffs_keep_error_origin_after_shared_discovery_failure() {
    let mut coordinator = coordinator();
    let mut second = process_state(&coordinator);
    second.identity = identity(43, 7);
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .insert(43, second);
    for id in [42, 43] {
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim_for(
                    id,
                    ControlOwner::AdaptiveEngine,
                    CpuAllocationRequest::HardAffinity {
                        selection: test_selection(3),
                    },
                    7,
                ),
                true,
            )
            .unwrap();
        let next = claim_for(
            id,
            ControlOwner::AdaptiveEngine,
            if id == 42 {
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(3),
                }
            } else {
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(12),
                }
            },
            7,
        );
        coordinator
            .claims
            .entry(ControlOwner::AdaptiveEngine)
            .or_default()
            .insert(next.target.key(), next.clone());
        coordinator
            .pending_reconciliations
            .insert(next.target.key(), PendingReconciliation::Handoff);
    }
    coordinator.platform.state.borrow_mut().fail_inventory = true;
    coordinator
        .platform
        .state
        .borrow_mut()
        .affinity_apply_failures_remaining = 1;
    let outcome = coordinator.reconcile_pending(Ok(&test_topology()), true, false);
    assert_eq!(outcome.failures.len(), 2);
    assert_eq!(
        coordinator.platform.state.borrow().processes[&42].affinity,
        3
    );
    assert_eq!(
        coordinator.platform.state.borrow().processes[&43].affinity,
        15
    );
    assert_eq!(coordinator.pending_reconciliations.len(), 1);
    assert!(matches!(
        coordinator.pending_reconciliations[&target(42, 7).key()],
        PendingReconciliation::HandoffRetry
    ));
    coordinator.platform.state.borrow_mut().fail_inventory = false;
    assert!(coordinator
        .reconcile_pending(Ok(&test_topology()), true, true)
        .failures
        .is_empty());
    coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
}

#[test]
fn cached_discovery_failure_does_not_reclassify_later_target_errors() {
    let mut coordinator = coordinator();
    let mut inventory = CpuSetInventory::default();
    coordinator.platform.state.borrow_mut().fail_inventory = true;
    let soft = claim(
        ControlOwner::AdaptiveEngine,
        CpuAllocationRequest::SoftCpuSets {
            selection: test_selection(3),
        },
        7,
    );
    let hard = claim(
        ControlOwner::AdaptiveEngine,
        CpuAllocationRequest::HardAffinity {
            selection: test_selection(3),
        },
        7,
    );
    assert!(matches!(
        coordinator.apply_policy_claim(&mut inventory, Ok(&test_topology()), soft.clone(), true),
        Err(CpuAllocationApplyError::Discovery(_))
    ));
    coordinator
        .platform
        .state
        .borrow_mut()
        .affinity_apply_failures_remaining = 1;
    assert!(matches!(
        coordinator.apply_policy_claim(&mut inventory, Ok(&test_topology()), hard.clone(), true),
        Err(CpuAllocationApplyError::Target(
            ProcessControlError::Failed(_)
        ))
    ));
    coordinator.platform.state.borrow_mut().deny_open = true;
    assert!(matches!(
        coordinator.apply_policy_claim(&mut inventory, Ok(&test_topology()), soft, true),
        Err(CpuAllocationApplyError::Target(
            ProcessControlError::AccessDenied(_)
        ))
    ));
    coordinator.platform.state.borrow_mut().deny_open = false;
    assert!(coordinator
        .apply_policy_claim(&mut inventory, Ok(&test_topology()), hard, true)
        .is_ok());
    assert_eq!(process_state(&coordinator).affinity, 3);
    coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(process_state(&coordinator).affinity, 15);
}

#[test]
fn mapping_failure_is_shared_without_suppressing_apps_or_losing_assignments() {
    use crate::{action_log::ActionLog, cpu_allocation::CpuAllocationManager};
    let mut coordinator = coordinator();
    let mut second = process_state(&coordinator);
    second.identity = identity(43, 7);
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .insert(43, second);
    let mut manager = CpuAllocationManager::default();
    let mut log = ActionLog::default();
    let targets = || {
        vec![
            allocation_target(42, 3, false),
            allocation_target(43, 12, false),
        ]
    };
    let reconcile = |manager: &mut CpuAllocationManager,
                     coordinator: &mut CpuAllocationCoordinator<FakePlatform>,
                     log: &mut ActionLog| {
        manager.reconcile_targets(
            coordinator,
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
    reconcile(&mut manager, &mut coordinator, &mut log);
    assert_eq!(
        coordinator
            .platform
            .state
            .borrow()
            .events
            .iter()
            .filter(|e| *e == "cpu-set-inventory")
            .count(),
        1
    );
    coordinator.platform.state.borrow_mut().fail_inventory = true;
    for _ in 0..4 {
        coordinator.platform.state.borrow_mut().events.clear();
        let result = reconcile(&mut manager, &mut coordinator, &mut log);
        assert!(result.snapshot.auto_excluded_processes.is_empty());
        assert!(result.snapshot.last_error.is_some());
        assert_eq!(
            coordinator
                .platform
                .state
                .borrow()
                .events
                .iter()
                .filter(|e| *e == "cpu-set-inventory")
                .count(),
            1
        );
        assert_eq!(process_state(&coordinator).cpu_sets, vec![100, 101]);
        assert_eq!(
            coordinator.policy_managed_process_count(ControlOwner::CpuSetsSoft),
            2
        );
    }
    let key = process_state(&coordinator).identity.key();
    coordinator
        .pending_reconciliations
        .insert(key, PendingReconciliation::Handoff);
    assert!(!coordinator
        .reconcile_pending(Ok(&test_topology()), true, false)
        .failures
        .is_empty());
    assert!(!coordinator.has_pending_immediate_reconciliation());
    assert!(coordinator.has_pending_release_retry());
    reconcile(&mut manager, &mut coordinator, &mut log);
    assert!(coordinator
        .pending_reconciliations
        .values()
        .all(|pending| { matches!(pending, PendingReconciliation::HandoffRetry) }));
    coordinator.platform.state.borrow_mut().events.clear();
    coordinator.reconcile_pending(Ok(&test_topology()), true, false);
    assert!(coordinator.platform.state.borrow().events.is_empty());
    coordinator.platform.state.borrow_mut().fail_inventory = false;
    coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(!coordinator.has_pending_reconciliation());
    assert!(reconcile(&mut manager, &mut coordinator, &mut log)
        .snapshot
        .last_error
        .is_none());
    coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
}

#[test]
fn zone_generation_orders_background_first_and_preserves_handoff_baselines() {
    use crate::{
        action_log::{ActionLog, ActionLogFeature},
        cpu_allocation::CpuAllocationManager,
    };
    let mut coordinator = coordinator();
    let mut foreground = process_state(&coordinator);
    foreground.identity = identity(43, 7);
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .insert(43, foreground);
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let mut log = ActionLog::default();
    let fallback = || vec![allocation_target(42, 3, true)];
    manager.reconcile_targets(
        &mut coordinator,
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
    assert_eq!(process_state(&coordinator).affinity, 3);
    let zones = || {
        Some((
            vec![allocation_target(42, 1, false)],
            vec![allocation_target(43, 14, false)],
        ))
    };
    let result = manager.reconcile_targets(
        &mut coordinator,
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
    assert_eq!(process_state(&coordinator).affinity, 15);
    let events = coordinator.platform.state.borrow().events.clone();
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
        &mut coordinator,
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
        coordinator
            .platform
            .state
            .borrow()
            .events
            .iter()
            .filter(|e| *e != "cpu-set-inventory")
            .count(),
        writes,
        "unchanged placement must not write again"
    );
    manager.reconcile_targets(
        &mut coordinator,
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
    assert_eq!(process_state(&coordinator).affinity, 3);
    assert!(coordinator.platform.state.borrow().processes[&43]
        .cpu_sets
        .is_empty());
    manager.reconcile_targets(
        &mut coordinator,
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
    assert_eq!(process_state(&coordinator).affinity, 15);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
}

#[test]
fn failed_or_shadowed_background_never_narrows_foreground() {
    use crate::{
        action_log::{ActionLog, ActionLogFeature},
        cpu_allocation::CpuAllocationManager,
    };
    for failure in 0..4 {
        let mut coordinator = coordinator();
        let mut foreground = process_state(&coordinator);
        foreground.identity = identity(43, 7);
        coordinator
            .platform
            .state
            .borrow_mut()
            .processes
            .insert(43, foreground);
        match failure {
            0 => {
                coordinator
                    .platform
                    .state
                    .borrow_mut()
                    .fail_next_cpu_sets_apply = true
            }
            1 => coordinator.platform.state.borrow_mut().fail_next_commit = true,
            2 => {
                coordinator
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
                coordinator
                    .platform
                    .state
                    .borrow_mut()
                    .denied_processes
                    .insert(42);
            }
        }
        let mut manager =
            CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
        let result = manager.reconcile_targets(
            &mut coordinator,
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
        assert!(coordinator.platform.state.borrow().processes[&43]
            .cpu_sets
            .is_empty());
        assert!(!coordinator
            .platform
            .state
            .borrow()
            .events
            .iter()
            .any(|e| e == "apply-cpu-sets:[101, 102, 103]"));
    }
}

#[test]
fn partial_foreground_failure_withdraws_successful_zone_roles() {
    use crate::{
        action_log::{ActionLog, ActionLogFeature},
        cpu_allocation::CpuAllocationManager,
    };
    let mut coordinator = coordinator();
    for id in [43, 44] {
        let mut process = process_state(&coordinator);
        process.identity = identity(id, 7);
        coordinator
            .platform
            .state
            .borrow_mut()
            .processes
            .insert(id, process);
    }
    coordinator
        .platform
        .state
        .borrow_mut()
        .denied_processes
        .insert(44);
    let mut manager =
        CpuAllocationManager::with_action_log_feature(ActionLogFeature::AdaptiveEngine);
    let result = manager.reconcile_targets(
        &mut coordinator,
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
    assert!(coordinator.platform.state.borrow().processes[&43]
        .cpu_sets
        .is_empty());
    // The failed foreground executable is suppressed; no successful zone claim is retained.
    assert!(coordinator
        .claims
        .get(&ControlOwner::AdaptiveEngine)
        .is_none_or(|claims| claims.keys().all(|key| *key == target(42, 7).key())));
}

#[test]
fn pass_end_reconciliation_hands_off_precedence_without_resubmission() {
    let mut coordinator = coordinator();
    let workload_key = target(42, 7).key();
    assert_eq!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        ),
        Ok(CpuAllocationApplyOutcome::Applied)
    );
    assert_eq!(process_state(&coordinator).affinity, 0b0011);

    assert_eq!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        ),
        Ok(CpuAllocationApplyOutcome::Applied)
    );
    let state = process_state(&coordinator);
    assert_eq!(state.affinity, 0b1111);
    assert_eq!(state.cpu_sets, vec![101]);
    assert!(coordinator.managed_affinity.is_empty());
    assert_eq!(coordinator.managed_cpu_sets.len(), 1);

    assert_eq!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0110),
                },
                7,
            ),
            true,
        ),
        Ok(CpuAllocationApplyOutcome::Shadowed)
    );
    let summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(summary.restored_owners.is_empty());
    assert!(coordinator.has_pending_immediate_reconciliation());
    let state = process_state(&coordinator);
    assert_eq!(state.cpu_sets, vec![101]);
    assert_eq!(state.affinity, 0b1111);

    let reconciliation = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(reconciliation.failures.is_empty());
    assert_eq!(reconciliation.applications.len(), 1);
    assert_eq!(
        reconciliation.applications[0].owner,
        ControlOwner::ProcessorAffinityHard
    );
    let state = process_state(&coordinator);
    assert!(state.cpu_sets.is_empty());
    assert_eq!(state.affinity, 0b0110);
    assert!(!coordinator.has_pending_immediate_reconciliation());

    coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert_eq!(process_state(&coordinator).affinity, 0b0110);
    let reconciliation = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(reconciliation.failures.is_empty());
    assert_eq!(reconciliation.applications.len(), 1);
    assert_eq!(
        reconciliation.applications[0].owner,
        ControlOwner::AdaptiveEngine
    );
    assert_eq!(process_state(&coordinator).affinity, 0b0011);

    let summary = coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
    assert!(summary.failures.is_empty());
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert!(coordinator.effective_claim(&workload_key).is_none());
    assert!(!coordinator.has_managed_state());
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn immediate_handoff_skips_an_unrelated_release_retry() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.processes.get_mut(&42).unwrap().cpu_sets = vec![103];
        state.fail_next_cpu_sets_relinquish = true;
    }
    let release = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert_eq!(release.failures.len(), 1);
    assert!(coordinator.has_pending_release_retry());

    coordinator.platform.state.borrow_mut().processes.insert(
        43,
        FakeProcessState {
            identity: identity(43, 8),
            affinity: 0b1111,
            system_affinity: 0b1111,
            cpu_sets: Vec::new(),
        },
    );
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim_for(
                43,
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0001),
                },
                8,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim_for(
                43,
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0110),
                },
                8,
            ),
            true,
        )
        .unwrap();
    coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert!(coordinator.has_pending_immediate_reconciliation());
    coordinator
        .platform
        .state
        .borrow_mut()
        .fail_next_cpu_sets_relinquish = true;

    let handoff = coordinator.reconcile_pending(Ok(&test_topology()), true, false);
    assert_eq!(handoff.applications.len(), 1);
    assert_eq!(handoff.applications[0].process_id, 43);
    assert!(
        coordinator
            .platform
            .state
            .borrow()
            .fail_next_cpu_sets_relinquish
    );
    assert!(coordinator.has_pending_release_retry());

    let failed_retry = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(failed_retry.releases.failures.is_empty());
    assert!(coordinator.has_pending_release_retry());
    let completed_retry = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(completed_retry.releases.failures.is_empty());
    assert!(!coordinator.has_pending_release_retry());
    coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
}

#[test]
fn changed_effective_claim_promotes_a_cleanup_retry_to_handoff() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0001),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0110),
                },
                7,
            ),
            true,
        )
        .unwrap();

    coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.reject_disallowed_cross_session_open = true;
        state.fail_next_commit = true;
        state.fail_next_cpu_sets_relinquish = true;
    }
    let failed_handoff = coordinator.reconcile_pending(Ok(&test_topology()), false, false);
    assert_eq!(failed_handoff.failures.len(), 1);
    assert_eq!(failed_handoff.releases.failures.len(), 1);
    assert!(coordinator.has_pending_release_retry());
    assert!(!coordinator.has_pending_immediate_reconciliation());

    coordinator
        .platform
        .state
        .borrow_mut()
        .reject_disallowed_cross_session_open = false;
    coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert!(coordinator.has_pending_immediate_reconciliation());
    assert!(!coordinator.has_pending_release_retry());

    let handoff = coordinator.reconcile_pending(Ok(&test_topology()), true, false);
    assert!(handoff.failures.is_empty());
    assert_eq!(handoff.applications.len(), 1);
    assert_eq!(handoff.applications[0].owner, ControlOwner::AdaptiveEngine);
    assert_eq!(process_state(&coordinator).affinity, 0b0001);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
    coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
}

#[test]
fn final_lower_claim_removal_restores_the_actual_managed_owner() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();

    let soft_summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(soft_summary.restored_owners.is_empty());
    assert_eq!(process_state(&coordinator).cpu_sets, vec![101]);

    let adaptive_summary = coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(
        adaptive_summary.restored_owners,
        vec![ControlOwner::CpuSetsSoft]
    );
    let state = process_state(&coordinator);
    assert!(state.cpu_sets.is_empty());
    assert_eq!(state.affinity, 0b1111);
    assert!(!coordinator.has_managed_state());
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn releasing_a_shadowed_claim_does_not_reconcile_the_effective_owner() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    assert_eq!(
        coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        ),
        Ok(CpuAllocationApplyOutcome::Shadowed)
    );

    let summary = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert!(summary.restored_owners.is_empty());
    assert!(summary.failures.is_empty());
    assert!(!coordinator.has_pending_reconciliation());
    let state = process_state(&coordinator);
    assert_eq!(state.cpu_sets, vec![101]);
    assert_eq!(state.affinity, 0b1111);
}

#[test]
fn failed_soft_mode_switch_restores_the_previous_hard_claim() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .fail_next_cpu_sets_apply = true;

    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::CpuSetsSoft,
            CpuAllocationRequest::SoftCpuSets {
                selection: test_selection(0b0100),
            },
            7,
        ),
        true,
    );
    assert!(result.is_err());
    let state = process_state(&coordinator);
    assert_eq!(state.affinity, 0b0011);
    assert!(state.cpu_sets.is_empty());
    assert_eq!(coordinator.managed_affinity.len(), 1);
    assert!(coordinator.managed_cpu_sets.is_empty());
    assert!(coordinator
        .claims
        .get(&ControlOwner::CpuSetsSoft)
        .is_none_or(BTreeMap::is_empty));
}

#[test]
fn exit_switching_to_hard_affinity_does_not_reapply_cpu_sets() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.events.clear();
        state.next_affinity_error = Some(ProcessControlError::ProcessExited);
    }
    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0110),
            },
            7,
        ),
        true,
    );
    assert_eq!(
        result,
        Err(CpuAllocationApplyError::Target(
            ProcessControlError::ProcessExited
        ))
    );
    let state = coordinator.platform.state.borrow();
    assert_eq!(state.events.last().unwrap(), "apply-affinity:0x6");
    assert!(coordinator.managed_affinity.is_empty());
    assert!(coordinator.managed_cpu_sets.is_empty());
}

#[test]
fn failed_hard_mode_switch_restores_the_previous_soft_claim() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .affinity_apply_failures_remaining = 1;

    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0110),
            },
            7,
        ),
        true,
    );
    assert!(result.is_err());
    let state = process_state(&coordinator);
    assert_eq!(state.affinity, 0b1111);
    assert_eq!(state.cpu_sets, vec![101]);
    assert!(coordinator.managed_affinity.is_empty());
    assert_eq!(coordinator.managed_cpu_sets.len(), 1);
}

#[test]
fn uncertain_switch_reapply_keeps_restoration_state() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    let identity = identity(42, 7);
    let previous = coordinator
        .release_affinity_for_switch(&identity, &42)
        .unwrap()
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .affinity_apply_failures_remaining = 2;

    let result = coordinator.reapply_affinity(&identity, &42, previous);
    assert!(result.is_err());
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(coordinator.managed_affinity.len(), 1);
    assert_eq!(
        coordinator.managed_affinity.values().next().unwrap().owner,
        ControlOwner::AdaptiveEngine
    );

    let summary = coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
    assert!(summary.failures.is_empty());
    assert!(!coordinator.has_managed_state());
}

#[test]
fn external_affinity_break_is_relinquished_without_overwrite() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .get_mut(&42)
        .unwrap()
        .affinity = 0b0101;

    let summary = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert!(summary.failures.is_empty());
    assert!(summary.restored_owners.is_empty());
    assert_eq!(process_state(&coordinator).affinity, 0b0101);
    assert!(coordinator.managed_affinity.is_empty());
    assert!(coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "forget-affinity:7"));
}

#[test]
fn affinity_limit_intersects_the_current_mask_and_preserves_an_external_change() {
    let mut coordinator = coordinator();
    let topology = test_topology();
    let mut inventory = CpuSetInventory::default();
    let request = claim(
        ControlOwner::CpuLimiter,
        CpuAllocationRequest::AffinityLimit {
            selection: test_selection(0b0011),
        },
        7,
    );
    let set_affinity = |coordinator: &CpuAllocationCoordinator<FakePlatform>, affinity| {
        coordinator
            .platform
            .state
            .borrow_mut()
            .processes
            .get_mut(&42)
            .unwrap()
            .affinity = affinity;
    };
    set_affinity(&coordinator, 0b0110);
    assert_eq!(
        coordinator
            .apply_policy_claim(&mut inventory, Ok(&topology), request.clone(), true)
            .unwrap(),
        CpuAllocationApplyOutcome::Applied
    );
    assert_eq!(process_state(&coordinator).affinity, 0b0010);
    assert_eq!(
        coordinator.effective_affinity_limit_count(&request.target.key()),
        Some(1)
    );
    set_affinity(&coordinator, 0b0101);
    assert_eq!(
        coordinator
            .apply_policy_claim(&mut inventory, Ok(&topology), request, true)
            .unwrap(),
        CpuAllocationApplyOutcome::NoUsableTarget
    );
    assert!(coordinator
        .release_all_policy(ControlOwner::CpuLimiter)
        .failures
        .is_empty());
    assert_eq!(process_state(&coordinator).affinity, 0b0101);
    assert!(!coordinator.has_managed_state());
}

#[test]
fn affinity_limit_yields_to_external_cpu_sets_and_explicit_placement() {
    let mut coordinator = coordinator();
    let topology = test_topology();
    let mut inventory = CpuSetInventory::default();
    let request = claim(
        ControlOwner::CpuLimiter,
        CpuAllocationRequest::AffinityLimit {
            selection: test_selection(0b0011),
        },
        7,
    );
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .get_mut(&42)
        .unwrap()
        .cpu_sets = vec![102];
    assert_eq!(
        coordinator
            .apply_policy_claim(&mut inventory, Ok(&topology), request.clone(), true)
            .unwrap(),
        CpuAllocationApplyOutcome::NoUsableTarget
    );
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(process_state(&coordinator).cpu_sets, vec![102]);
    assert!(coordinator
        .release_all_policy(ControlOwner::CpuLimiter)
        .failures
        .is_empty());
    coordinator
        .apply_policy_claim(
            &mut inventory,
            Ok(&topology),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b1000),
                },
                7,
            ),
            true,
        )
        .unwrap();
    assert_eq!(
        coordinator
            .apply_policy_claim(&mut inventory, Ok(&topology), request, true)
            .unwrap(),
        CpuAllocationApplyOutcome::Shadowed
    );
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert_eq!(process_state(&coordinator).cpu_sets, vec![103]);
}

#[test]
fn external_cpu_sets_break_is_relinquished_without_overwrite() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .processes
        .get_mut(&42)
        .unwrap()
        .cpu_sets = vec![103];

    let summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(summary.failures.is_empty());
    assert!(summary.restored_owners.is_empty());
    assert_eq!(process_state(&coordinator).cpu_sets, vec![103]);
    assert!(coordinator.managed_cpu_sets.is_empty());
    assert!(coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "forget-cpu-sets:7"));
}

#[test]
fn failed_release_is_retried_without_reapplying_a_claim() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.processes.get_mut(&42).unwrap().cpu_sets = vec![103];
        state.fail_next_cpu_sets_relinquish = true;
    }

    let release = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert_eq!(release.failures.len(), 1);
    assert!(coordinator.has_pending_reconciliation());
    assert!(!coordinator.has_pending_immediate_reconciliation());
    assert_eq!(process_state(&coordinator).cpu_sets, vec![103]);

    coordinator
        .platform
        .state
        .borrow_mut()
        .fail_next_cpu_sets_relinquish = true;
    let failed_retry = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(failed_retry.applications.is_empty());
    assert!(failed_retry.failures.is_empty());
    assert!(failed_retry.releases.failures.is_empty());
    assert!(coordinator.has_pending_reconciliation());

    let retry = coordinator.reconcile_pending(Ok(&test_topology()), true, true);
    assert!(retry.applications.is_empty());
    assert!(retry.failures.is_empty());
    assert!(retry.releases.failures.is_empty());
    assert_eq!(process_state(&coordinator).cpu_sets, vec![103]);
    assert!(!coordinator.has_managed_state());
    assert!(!coordinator.has_pending_reconciliation());
}

#[test]
fn apply_policy_claim_forwards_cross_session_setting() {
    let mut coordinator = coordinator();
    coordinator
        .platform
        .state
        .borrow_mut()
        .reject_disallowed_cross_session_open = true;

    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0100),
            },
            7,
        ),
        false,
    );
    assert!(matches!(
        result,
        Err(CpuAllocationApplyError::Target(
            ProcessControlError::AccessDenied(_)
        ))
    ));
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert!(coordinator.managed_affinity.is_empty());
    assert_eq!(
        coordinator.platform.state.borrow().open_cross_session_flags,
        vec![false]
    );
}

#[test]
fn failed_pending_handoff_restores_outgoing_state_without_retry_spam() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::AdaptiveEngine,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .platform
        .state
        .borrow_mut()
        .reject_disallowed_cross_session_open = true;

    coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    let reconciliation = coordinator.reconcile_pending(Ok(&test_topology()), false, true);
    assert_eq!(reconciliation.failures.len(), 1);
    assert_eq!(
        reconciliation.failures[0].owner,
        ControlOwner::AdaptiveEngine
    );
    assert_eq!(
        reconciliation.releases.restored_owners,
        vec![ControlOwner::CpuSetsSoft]
    );
    let state = process_state(&coordinator);
    assert!(state.cpu_sets.is_empty());
    assert_eq!(state.affinity, 0b1111);
    assert!(!coordinator.has_managed_state());
    assert!(!coordinator.has_pending_reconciliation());
    let open_count = coordinator
        .platform
        .state
        .borrow()
        .open_cross_session_flags
        .len();
    assert_eq!(
        &coordinator.platform.state.borrow().open_cross_session_flags[open_count - 2..],
        &[false, true]
    );

    let empty = coordinator.reconcile_pending(Ok(&test_topology()), false, true);
    assert!(empty.applications.is_empty());
    assert!(empty.failures.is_empty());
    assert_eq!(
        coordinator
            .platform
            .state
            .borrow()
            .open_cross_session_flags
            .len(),
        open_count
    );
}

#[test]
fn pid_reuse_relinquishes_the_old_identity_before_applying_the_new_process() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().processes.insert(
        42,
        FakeProcessState {
            identity: identity(42, 8),
            affinity: 0b1110,
            system_affinity: 0b1111,
            cpu_sets: Vec::new(),
        },
    );

    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0100),
                },
                8,
            ),
            true,
        )
        .unwrap();
    assert_eq!(process_state(&coordinator).affinity, 0b0100);
    assert_eq!(coordinator.managed_affinity.len(), 1);
    assert_eq!(
        coordinator
            .managed_affinity
            .keys()
            .next()
            .unwrap()
            .creation_time,
        8
    );
    assert!(coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "forget-affinity:7"));
}

#[test]
fn commit_failure_retains_the_verified_affinity_and_original_baseline() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().events.clear();
    coordinator.platform.state.borrow_mut().fail_next_commit = true;
    let result = coordinator.apply_policy_claim(
        &mut CpuSetInventory::default(),
        Ok(&test_topology()),
        claim(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0101),
            },
            7,
        ),
        true,
    );
    assert!(result.is_err());
    assert_eq!(process_state(&coordinator).affinity, 0b0101);
    let managed = &coordinator.managed_affinity[&identity(42, 7)];
    assert_eq!(managed.baseline, 0b1111);
    assert_eq!(managed.expected, 0b0101);
    assert!(!coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "forget-affinity:7"));
    assert_eq!(
        coordinator
            .platform
            .state
            .borrow()
            .events
            .iter()
            .filter(|event| event.starts_with("apply-affinity:"))
            .count(),
        1
    );
    coordinator.shutdown().unwrap();
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
}

#[test]
fn commit_failure_retains_the_verified_cpu_sets_and_original_baseline() {
    let mut coordinator = coordinator();
    for (mask, fail) in [(0b0011, false), (0b0101, true)] {
        if fail {
            let mut state = coordinator.platform.state.borrow_mut();
            state.events.clear();
            state.fail_next_commit = true;
        }
        let result = coordinator.apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(mask),
                },
                7,
            ),
            true,
        );
        assert_eq!(result.is_err(), fail);
    }
    assert_eq!(process_state(&coordinator).cpu_sets, [100, 102]);
    let managed = &coordinator.managed_cpu_sets[&identity(42, 7)];
    assert!(managed.baseline.is_empty());
    assert_eq!(managed.expected, [100, 102]);
    assert!(!coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event.starts_with("forget-cpu-sets:")));
    assert_eq!(
        coordinator
            .platform
            .state
            .borrow()
            .events
            .iter()
            .filter(|event| event.starts_with("apply-cpu-sets:"))
            .count(),
        1
    );
    coordinator.shutdown().unwrap();
    assert!(process_state(&coordinator).cpu_sets.is_empty());
}

#[test]
fn uncertain_compensation_keeps_the_intent_pending_and_the_first_baseline() {
    for soft in [false, true] {
        let mut coordinator = coordinator();
        let owner = if soft {
            ControlOwner::CpuSetsSoft
        } else {
            ControlOwner::ProcessorAffinityHard
        };
        let request = |mask| {
            if soft {
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(mask),
                }
            } else {
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(mask),
                }
            }
        };
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(owner, request(3), 7),
                true,
            )
            .unwrap();
        {
            let mut state = coordinator.platform.state.borrow_mut();
            state.events.clear();
            // Initial observation succeeds; both the target and compensation readbacks fail.
            let failures = VecDeque::from([false, true, true]);
            if soft {
                state.cpu_sets_query_failures = failures;
            } else {
                state.affinity_query_failures = failures;
            }
        }
        assert!(coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim(owner, request(5), 7),
                true
            )
            .is_err());
        if soft {
            assert_eq!(process_state(&coordinator).cpu_sets, [100, 101]);
            let managed = &coordinator.managed_cpu_sets[&identity(42, 7)];
            assert!(managed.baseline.is_empty());
            assert_eq!(managed.expected, [100, 102]);
        } else {
            assert_eq!(process_state(&coordinator).affinity, 3);
            let managed = &coordinator.managed_affinity[&identity(42, 7)];
            assert_eq!(managed.baseline, 15);
            assert_eq!(managed.expected, 5);
        }
        let state = coordinator.platform.state.borrow();
        assert_eq!(
            state
                .events
                .iter()
                .filter(|event| *event == "retain-pending")
                .count(),
            1
        );
        assert!(!state
            .events
            .iter()
            .any(|event| event == "commit" || event.starts_with("forget-")));
    }
}

#[test]
fn invalid_affinity_restore_keeps_ownership_until_a_successful_retry() {
    let error = ProcessOperationError::Failed {
        operation: "restore affinity",
        code: 87, // ERROR_INVALID_PARAMETER from a retained process-handle operation.
    };

    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.events.clear();
        state.next_affinity_error = Some(map_cpu_allocation_error(error));
    }

    let release = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert_eq!(release.failures.len(), 1);
    assert!(matches!(
        release.failures[0].error,
        ProcessControlError::Failed(_)
    ));
    let managed = &coordinator.managed_affinity[&identity(42, 7)];
    assert_eq!(managed.baseline, 0b1111);
    assert_eq!(managed.expected, 0b0011);
    assert_eq!(process_state(&coordinator).affinity, 0b0011);
    assert!(!coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event.starts_with("forget-affinity:")));

    let retry = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
    assert!(retry.failures.is_empty());
    assert_eq!(process_state(&coordinator).affinity, 0b1111);
    assert!(!coordinator.has_managed_state());
}

#[test]
fn shutdown_keeps_confirmed_exit_when_reopening_is_denied() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().exit_on_apply = true;
    assert!(coordinator.shutdown().is_ok());
    assert!(coordinator.managed_cpu_sets.is_empty());
    assert!(!coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "retain-pending"));
}

#[test]
fn helper_exit_allows_verified_release_retry_without_a_new_claim() {
    for (hard, verify_rebound) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut coordinator = coordinator();
        let mut inventory = CpuSetInventory::default();
        let topology = test_topology();
        let baseline = process_state(&coordinator);
        let selection = test_selection(0b0010);
        let claim = if hard {
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity { selection },
                7,
            )
        } else {
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets { selection },
                7,
            )
        };
        assert_eq!(
            coordinator
                .apply_policy_claim(&mut inventory, Ok(&topology), claim.clone(), true)
                .unwrap(),
            CpuAllocationApplyOutcome::Applied,
        );
        let managed = process_state(&coordinator);
        coordinator.platform.state.borrow_mut().reject_begin = true;
        assert!(coordinator.shutdown().is_err());
        assert!(coordinator.has_managed_state());
        assert_eq!(process_state(&coordinator).affinity, managed.affinity);
        assert_eq!(process_state(&coordinator).cpu_sets, managed.cpu_sets);

        {
            let mut state = coordinator.platform.state.borrow_mut();
            state.helper_exited = true;
            state.ignore_next_apply = true;
        }
        assert!(coordinator.shutdown().is_err());
        assert!(coordinator.has_managed_state());
        assert_eq!(process_state(&coordinator).affinity, managed.affinity);
        assert_eq!(process_state(&coordinator).cpu_sets, managed.cpu_sets);

        if verify_rebound {
            {
                let mut state = coordinator.platform.state.borrow_mut();
                if hard {
                    state.next_affinity_readback = Some(0b0100);
                } else {
                    state.next_cpu_sets_readback = Some(vec![102]);
                }
            }
            assert!(coordinator.shutdown().is_err());
            let drift = process_state(&coordinator);
            assert!(coordinator
                .apply_policy_claim(&mut inventory, Ok(&topology), claim.clone(), true)
                .is_err());
            assert_eq!(process_state(&coordinator).affinity, drift.affinity);
            assert_eq!(process_state(&coordinator).cpu_sets, drift.cpu_sets);
            coordinator
                .platform
                .state
                .borrow_mut()
                .processes
                .insert(42, managed.clone());
            assert!(coordinator
                .shutdown()
                .unwrap_err()
                .contains("restoration remains unconfirmed"));
            assert_eq!(process_state(&coordinator).affinity, managed.affinity);
            assert_eq!(process_state(&coordinator).cpu_sets, managed.cpu_sets);
            coordinator
                .platform
                .state
                .borrow_mut()
                .processes
                .insert(42, baseline.clone());
        }

        coordinator.shutdown().unwrap();
        assert!(!coordinator.has_managed_state());
        assert!(coordinator
            .apply_policy_claim(&mut inventory, Ok(&topology), claim, true)
            .is_err());
        assert_eq!(process_state(&coordinator).affinity, baseline.affinity);
        assert_eq!(process_state(&coordinator).cpu_sets, baseline.cpu_sets);
    }
}

#[test]
fn release_commit_failure_keeps_the_cpu_sets_baseline_and_relinquishes() {
    let mut coordinator = coordinator();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().fail_next_commit = true;

    let summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(summary.failures.is_empty());
    assert_eq!(summary.restored_owners, vec![ControlOwner::CpuSetsSoft]);
    assert!(process_state(&coordinator).cpu_sets.is_empty());
    assert!(coordinator.managed_cpu_sets.is_empty());
    assert!(coordinator
        .platform
        .state
        .borrow()
        .events
        .iter()
        .any(|event| event == "forget-cpu-sets:7"));
}

#[test]
fn shutdown_restores_properties_in_reverse_apply_order() {
    let mut coordinator = coordinator();
    coordinator.platform.state.borrow_mut().processes.insert(
        43,
        FakeProcessState {
            identity: identity(43, 9),
            affinity: 0b1111,
            system_affinity: 0b1111,
            cpu_sets: Vec::new(),
        },
    );
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim(
                ControlOwner::ProcessorAffinityHard,
                CpuAllocationRequest::HardAffinity {
                    selection: test_selection(0b0011),
                },
                7,
            ),
            true,
        )
        .unwrap();
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&test_topology()),
            claim_for(
                43,
                ControlOwner::CpuSetsSoft,
                CpuAllocationRequest::SoftCpuSets {
                    selection: test_selection(0b0010),
                },
                9,
            ),
            true,
        )
        .unwrap();
    coordinator.platform.state.borrow_mut().events.clear();

    coordinator.shutdown().unwrap();
    let state = coordinator.platform.state.borrow();
    let cpu_sets_release = state
        .events
        .iter()
        .position(|event| event.starts_with("begin-cpu-sets:"))
        .unwrap();
    let affinity_release = state
        .events
        .iter()
        .position(|event| event.starts_with("begin-affinity:"))
        .unwrap();
    assert!(cpu_sets_release < affinity_release);
    assert!(state.processes[&43].cpu_sets.is_empty());
    assert_eq!(state.processes[&42].affinity, 0b1111);
}

#[test]
fn target_affinity_mask_preserves_group_zero() {
    assert_eq!(target_affinity_mask(0b1110, 0b0110), None);
    assert_eq!(target_affinity_mask(0b1000, 0b0111), None);
    assert!(Path::new(r"C:\Apps\worker.exe").is_absolute());
}

#[test]
#[ignore = "requires Windows group 0 with two available processors; modifies a disposable process"]
fn native_guarded_hard_affinity_applies_and_restores_an_owned_process() {
    use crate::{
        config::{CpuAllocationRule, CpuAllocationSettings, ProcessGuardSettings},
        cpu_allocation::{CpuAllocationManager, CpuAllocationMode},
        platform::windows::process,
        runtime::observations::CycleObservations,
    };

    crate::control::process_guard_fixture::with_guarded_process(
        "hard-affinity",
        |process, path, _| {
            let readback = process::open_safety_only(process.id).unwrap();
            windows_cpu_allocation::validate_group_zero_affinity(&readback).unwrap();
            let read_mask = || windows_cpu_allocation::query_affinity(&readback).unwrap().0;
            let baseline = read_mask();
            assert!(
                baseline.count_ones() > 1,
                "the disposable process needs two available processors"
            );
            let requested = 1usize << baseline.trailing_zeros();
            let topology = windows_cpu_allocation::topology::query().unwrap();
            let selection =
                CpuSelection::from_group_zero_mask(&topology, requested as u64).unwrap();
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
            let feature = ActionLogFeature::ProcessorAffinityHard;
            let mut manager = CpuAllocationManager::with_action_log_feature(feature);
            let mut coordinator = CpuAllocationCoordinator::default();
            let mut log = ActionLog::default();
            let mut update = |guard: &ProcessGuardSettings| {
                let snapshot = manager.update(
                    &mut coordinator,
                    ControlOwner::ProcessorAffinityHard,
                    &settings,
                    &[],
                    guard,
                    (CpuAllocationMode::HardAffinity, feature),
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
        },
    );
}

#[test]
#[ignore = "modifies and restores a disposable Windows process; run in explicit integration QA"]
fn cpu_allocation_live_apply_and_clean_release() -> Result<(), String> {
    struct DisposableProcess(Child);

    impl Drop for DisposableProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut executable_path = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    executable_path.push(r"System32\PING.EXE");
    let child = Command::new(&executable_path)
        .args(["-n", "30", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not start disposable process: {error}"))?;
    let child = DisposableProcess(child);
    let deadline = Instant::now() + Duration::from_secs(2);
    let action_target = loop {
        match crate::foreground::capture_process_action_target(child.0.id(), &executable_path, true)
        {
            Ok(target) => break target,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let target = ProcessControlTarget::from_action_target(&action_target);
    let mut coordinator = CpuAllocationCoordinator::default();
    let topology =
        windows_cpu_allocation::topology::query().map_err(|error| format!("{error:?}"))?;

    let (_, process) = coordinator
        .platform
        .open(&target, true)
        .map_err(|error| error.to_string())?;
    let (baseline_affinity, system_affinity) = coordinator
        .platform
        .query_affinity(&process)
        .map_err(|error| error.to_string())?;
    let available_affinity = baseline_affinity & system_affinity;
    if topology.groups().len() == 1
        && topology.groups()[0].number == 0
        && available_affinity.count_ones() > 1
    {
        let expected_affinity = 1_usize << available_affinity.trailing_zeros();
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&topology),
                CpuAllocationClaim {
                    target: target.clone(),
                    owner: ControlOwner::ProcessorAffinityHard,
                    balancing_generation: None,
                    request: CpuAllocationRequest::HardAffinity {
                        selection: CpuSelection::from_group_zero_mask(
                            &topology,
                            expected_affinity as u64,
                        )
                        .map_err(|error| error.to_string())?,
                    },
                },
                true,
            )
            .map_err(|error| error.to_string())?;
        let (_, process) = coordinator
            .platform
            .open(&target, true)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            coordinator
                .platform
                .query_affinity(&process)
                .map_err(|error| error.to_string())?
                .0,
            expected_affinity
        );
        let summary = coordinator.release_all_policy(ControlOwner::ProcessorAffinityHard);
        if let Some(failure) = summary.failures.first() {
            return Err(failure.error.to_string());
        }
        let (_, process) = coordinator
            .platform
            .open(&target, true)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            coordinator
                .platform
                .query_affinity(&process)
                .map_err(|error| error.to_string())?
                .0,
            baseline_affinity
        );
        println!("Processor Affinity (Hard) applied and restored in processor group 0.");
    }

    let (_, process) = coordinator
        .platform
        .open(&target, true)
        .map_err(|error| error.to_string())?;
    let mut baseline_cpu_sets = coordinator
        .platform
        .query_cpu_sets(&process)
        .map_err(|error| error.to_string())?;
    normalize_cpu_set_ids(&mut baseline_cpu_sets);
    if baseline_cpu_sets.is_empty()
        && topology.groups().len() == 1
        && topology.groups()[0].number == 0
        && topology.groups()[0].active_mask == system_affinity as u64
        && available_affinity.count_ones() > 1
    {
        let reduced = CpuAllocationClaim {
            target: target.clone(),
            owner: ControlOwner::AdaptiveEngine,
            balancing_generation: None,
            request: CpuAllocationRequest::ReduceAffinity {
                selection: CpuSelection::from_group_zero_mask(&topology, system_affinity as u64)
                    .map_err(|error| error.to_string())?,
                processors_to_remove: 1,
                preserve_custom_affinity: false,
            },
        };
        let mut inventory = CpuSetInventory::default();
        for expected in [
            CpuAllocationApplyOutcome::Applied,
            CpuAllocationApplyOutcome::Unchanged,
        ] {
            assert_eq!(
                coordinator
                    .apply_policy_claim(&mut inventory, Ok(&topology), reduced.clone(), true)
                    .map_err(|error| error.to_string())?,
                expected
            );
            let observed = coordinator
                .platform
                .query_affinity(&process)
                .map_err(|error| error.to_string())?
                .0;
            assert_eq!(observed & baseline_affinity, observed);
            assert_eq!(observed.count_ones(), available_affinity.count_ones() - 1);
        }
        let released = coordinator.release_all_policy(ControlOwner::AdaptiveEngine);
        if let Some(failure) = released.failures.first() {
            return Err(failure.error.to_string());
        }
        assert_eq!(
            coordinator
                .platform
                .query_affinity(&process)
                .map_err(|error| error.to_string())?
                .0,
            baseline_affinity
        );
        println!("Adaptive Engine affinity reduced and restored in processor group 0.");
    }
    let mut per_group = BTreeMap::new();
    for record in coordinator
        .platform
        .cpu_set_inventory()
        .map_err(|error| error.to_string())?
    {
        let processor = record.processor();
        per_group.entry(processor.group).or_insert(processor);
    }
    let active_groups: Vec<_> = topology.groups().iter().map(|group| group.number).collect();
    let inventory_groups: Vec<_> = per_group.keys().copied().collect();
    assert_eq!(
        inventory_groups, active_groups,
        "CPU Set inventory must cover every active processor group"
    );
    let selection = CpuSelection::bind(&topology, per_group.into_values().collect())
        .map_err(|error| error.to_string())?;
    let mut expected_cpu_sets = CpuSetInventory::default()
        .ids(&mut coordinator.platform, selection.processors())
        .map_err(|error| error.to_string())?;
    normalize_cpu_set_ids(&mut expected_cpu_sets);
    assert_ne!(
        expected_cpu_sets, baseline_cpu_sets,
        "the worker must start with different CPU Sets to verify a placement change"
    );
    coordinator
        .apply_policy_claim(
            &mut CpuSetInventory::default(),
            Ok(&topology),
            CpuAllocationClaim {
                target: target.clone(),
                owner: ControlOwner::CpuSetsSoft,
                balancing_generation: None,
                request: CpuAllocationRequest::SoftCpuSets { selection },
            },
            true,
        )
        .map_err(|error| error.to_string())?;
    let (_, process) = coordinator
        .platform
        .open(&target, true)
        .map_err(|error| error.to_string())?;
    let mut observed = coordinator
        .platform
        .query_cpu_sets(&process)
        .map_err(|error| error.to_string())?;
    normalize_cpu_set_ids(&mut observed);
    assert_eq!(observed, expected_cpu_sets);
    let summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    if let Some(failure) = summary.failures.first() {
        return Err(failure.error.to_string());
    }
    let (_, process) = coordinator
        .platform
        .open(&target, true)
        .map_err(|error| error.to_string())?;
    let mut observed = coordinator
        .platform
        .query_cpu_sets(&process)
        .map_err(|error| error.to_string())?;
    normalize_cpu_set_ids(&mut observed);
    assert_eq!(observed, baseline_cpu_sets);
    println!("CPU Sets (Soft) applied and restored for processor groups {active_groups:?}.");
    Ok(())
}

#[test]
fn resubmission_after_external_drift_restores_the_new_external_baseline() {
    for soft in [false, true] {
        let mut coordinator = coordinator();
        let owner = if soft {
            ControlOwner::CpuSetsSoft
        } else {
            ControlOwner::ProcessorAffinityHard
        };
        let request = if soft {
            CpuAllocationRequest::SoftCpuSets {
                selection: test_selection(0b0011),
            }
        } else {
            CpuAllocationRequest::HardAffinity {
                selection: test_selection(0b0011),
            }
        };
        let claim = claim(owner, request, 7);
        coordinator
            .apply_policy_claim(
                &mut CpuSetInventory::default(),
                Ok(&test_topology()),
                claim.clone(),
                true,
            )
            .unwrap();
        {
            let mut state = coordinator.platform.state.borrow_mut();
            let process = state.processes.get_mut(&42).unwrap();
            if soft {
                process.cpu_sets = vec![103];
            } else {
                process.affinity = 0b0101;
            }
        }

        assert_eq!(
            coordinator
                .apply_policy_claim(
                    &mut CpuSetInventory::default(),
                    Ok(&test_topology()),
                    claim,
                    true,
                )
                .unwrap(),
            CpuAllocationApplyOutcome::Applied
        );
        let summary = coordinator.release_all_policy(owner);
        assert!(summary.failures.is_empty());
        assert_eq!(summary.restored_owners, vec![owner]);
        let process = process_state(&coordinator);
        if soft {
            assert_eq!(process.cpu_sets, vec![103]);
            assert_eq!(process.affinity, 0b1111);
        } else {
            assert_eq!(process.affinity, 0b0101);
            assert!(process.cpu_sets.is_empty());
        }
        assert!(!coordinator.has_managed_state());
    }
}

#[test]
fn cpu_set_readback_normalization_and_read_failure_preserve_the_first_baseline() {
    let mut coordinator = coordinator();
    let mut inventory = CpuSetInventory::default();
    let claim = claim(
        ControlOwner::CpuSetsSoft,
        CpuAllocationRequest::SoftCpuSets {
            selection: test_selection(0b0011),
        },
        7,
    );
    coordinator
        .apply_policy_claim(&mut inventory, Ok(&test_topology()), claim.clone(), true)
        .unwrap();
    {
        let mut state = coordinator.platform.state.borrow_mut();
        state.processes.get_mut(&42).unwrap().cpu_sets = vec![101, 100, 101];
        state.events.clear();
    }
    assert_eq!(
        coordinator
            .apply_policy_claim(&mut inventory, Ok(&test_topology()), claim.clone(), true)
            .unwrap(),
        CpuAllocationApplyOutcome::Unchanged
    );
    assert!(coordinator.platform.state.borrow().events.is_empty());
    coordinator
        .platform
        .state
        .borrow_mut()
        .cpu_sets_query_failures
        .push_back(true);
    assert!(matches!(
        coordinator.apply_policy_claim(&mut inventory, Ok(&test_topology()), claim, true),
        Err(CpuAllocationApplyError::Target(
            ProcessControlError::Failed(_)
        ))
    ));
    let managed = coordinator.managed_cpu_sets.get(&identity(42, 7)).unwrap();
    assert!(managed.baseline.is_empty());
    assert_eq!(managed.expected, vec![100, 101]);
    assert!(coordinator.platform.state.borrow().events.is_empty());
    let summary = coordinator.release_all_policy(ControlOwner::CpuSetsSoft);
    assert!(summary.failures.is_empty());
    assert!(process_state(&coordinator).cpu_sets.is_empty());
    assert!(!coordinator.has_managed_state());
}
