use std::{
    cell::Cell,
    collections::VecDeque,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command},
    rc::Rc,
    time::{Duration, Instant},
};

use super::*;
use AdaptiveRestraintPreflight::{BlockedBy, Eligible, Ineligible};

mod adaptive_power;
pub(super) mod blocked_handoff;
mod joint_release;

use crate::platform::windows::priority_efficiency::{
    POWER_CURRENT_VERSION as PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    POWER_EXECUTION_SPEED as PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    POWER_IGNORE_TIMER_RESOLUTION as PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PRIORITY_ABOVE_NORMAL as ABOVE_NORMAL_PRIORITY_CLASS,
    PRIORITY_BELOW_NORMAL as BELOW_NORMAL_PRIORITY_CLASS, PRIORITY_HIGH as HIGH_PRIORITY_CLASS,
    PRIORITY_IDLE as IDLE_PRIORITY_CLASS, PRIORITY_NORMAL as NORMAL_PRIORITY_CLASS,
    PRIORITY_REALTIME as REALTIME_PRIORITY_CLASS,
};

#[derive(Clone)]
struct FakeProcess {
    identity: ProcessIdentity,
    priority: u32,
    power: PowerThrottlingState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FakeEvent {
    Priority(u32, u32),
    Power(u32, PowerThrottlingState),
    RelinquishPriority(u32, u64),
    RelinquishPower(u32, u64),
}

#[derive(Default)]
struct FakePlatform {
    exit_on_apply: bool,
    exit_on_priority_apply: bool,
    deny_open: bool,
    denied_opens: VecDeque<bool>,
    deny_open_for: Option<u32>,
    deny_once_for: Option<u32>,
    processes: BTreeMap<u32, FakeProcess>,
    events: Vec<FakeEvent>,
    open_sessions: Vec<bool>,
    unavailable_identity: VecDeque<bool>,
    priority_begins: usize,
    fail_next_priority_begin: bool,
    priority_drift_on_begin_failure: Option<u32>,
    priority_drift_on_begin: Option<u32>,
    recovery_helper_exited: bool,
    recovery_blocked: bool,
    fail_next_power_begin: bool,
    fail_next_priority_apply: bool,
    fail_after_priority_write: bool,
    priority_after_apply: Option<u32>,
    power_after_apply: Option<PowerThrottlingState>,
    fail_next_power_apply: bool,
    fail_next_priority_commit: bool,
    fail_next_power_commit: bool,
    fail_priority_relinquish: bool,
    fail_power_relinquish: bool,
    power_unavailable: bool,
    priority_query_failures: VecDeque<bool>,
    retained_intents: Rc<Cell<usize>>,
    relinquished_intents: Rc<Cell<usize>>,
    power_commit_failures: VecDeque<bool>,
}

struct FakeIntent {
    fail: bool,
    retained: Rc<Cell<usize>>,
    fail_relinquish: bool,
    relinquished: Rc<Cell<usize>>,
}

impl PriorityEfficiencyRecoveryIntent for FakeIntent {
    fn commit(self) -> Result<(), String> {
        if self.fail {
            Err("injected commit failure".to_owned())
        } else {
            Ok(())
        }
    }

    fn retain_pending(self, _reason: &str) -> Result<(), String> {
        self.retained.set(self.retained.get() + 1);
        Ok(())
    }

    fn relinquish(self) -> Result<(), String> {
        self.relinquished.set(self.relinquished.get() + 1);
        if self.fail_relinquish {
            Err("injected intent relinquishment failure".to_owned())
        } else {
            Ok(())
        }
    }
}

impl PriorityEfficiencyPlatform for FakePlatform {
    type Process = u32;
    type RecoveryIntent = FakeIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
        self.open_sessions.push(allow_cross_session_process_control);
        if self.denied_opens.pop_front() == Some(true)
            || self.deny_open
            || self.deny_open_for == Some(target.id)
            || self
                .deny_once_for
                .take_if(|pid| *pid == target.id)
                .is_some()
        {
            return Err(ProcessControlError::AccessDenied("open denied".into()));
        }
        let process = self
            .processes
            .get(&target.id)
            .ok_or(ProcessControlError::ProcessExited)?;
        if process.identity.key() != target.key() {
            return Err(ProcessControlError::ProcessExited);
        }
        if self.unavailable_identity.pop_front() == Some(true) {
            let error =
                crate::platform::windows::verified_process::VerificationError::IdentityUnavailable(
                    "injected identity comparison failure".into(),
                );
            return Err(error.into());
        }
        Ok((process.identity.clone(), target.id))
    }

    fn query_priority(&mut self, process: &Self::Process) -> Result<u32, ProcessControlError> {
        if self.priority_query_failures.pop_front() == Some(true) {
            return Err(ProcessControlError::Failed(
                "injected priority read failure".to_owned(),
            ));
        }
        self.processes
            .get(process)
            .map(|process| process.priority)
            .ok_or(ProcessControlError::ProcessExited)
    }

    fn query_power(
        &mut self,
        process: &Self::Process,
    ) -> Result<PowerThrottlingState, ProcessControlError> {
        if self.power_unavailable {
            return Err(ProcessControlError::Unavailable(
                "injected unavailable power state".to_owned(),
            ));
        }
        self.processes
            .get(process)
            .map(|process| process.power)
            .ok_or(ProcessControlError::ProcessExited)
    }

    fn begin_priority_change(
        &mut self,
        process: &Self::Process,
        _original: u32,
        _expected: u32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        self.priority_begins += 1;
        if self.recovery_blocked {
            return Err(ProcessControlError::Recovery(
                crate::action_log::MUTATION_RECOVERY_BLOCKED.to_owned(),
            ));
        }
        if std::mem::take(&mut self.fail_next_priority_begin) || self.recovery_helper_exited {
            if let Some(priority) = self.priority_drift_on_begin_failure.take() {
                self.processes.get_mut(process).unwrap().priority = priority;
            }
            return Err(ProcessControlError::Recovery(
                "injected priority begin failure".to_owned(),
            ));
        }
        if let Some(priority) = self.priority_drift_on_begin.take() {
            self.processes.get_mut(process).unwrap().priority = priority;
        }
        Ok(FakeIntent {
            fail: std::mem::take(&mut self.fail_next_priority_commit),
            retained: Rc::clone(&self.retained_intents),
            fail_relinquish: self.fail_priority_relinquish,
            relinquished: Rc::clone(&self.relinquished_intents),
        })
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        self.recovery_helper_exited
    }

    fn begin_power_change(
        &mut self,
        _process: &Self::Process,
        _original: PowerThrottlingState,
        _expected: PowerThrottlingState,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        if self.recovery_blocked {
            return Err(ProcessControlError::Recovery(
                crate::action_log::MUTATION_RECOVERY_BLOCKED.to_owned(),
            ));
        }
        if std::mem::take(&mut self.fail_next_power_begin) || self.recovery_helper_exited {
            return Err(ProcessControlError::Recovery(
                "injected power begin failure".to_owned(),
            ));
        }
        Ok(FakeIntent {
            fail: self
                .power_commit_failures
                .pop_front()
                .unwrap_or_else(|| std::mem::take(&mut self.fail_next_power_commit)),
            retained: Rc::clone(&self.retained_intents),
            fail_relinquish: self.fail_power_relinquish,
            relinquished: Rc::clone(&self.relinquished_intents),
        })
    }

    fn apply_priority(
        &mut self,
        process: &Self::Process,
        priority: u32,
    ) -> Result<(), ProcessControlError> {
        if std::mem::take(&mut self.exit_on_priority_apply) {
            self.processes.remove(process);
            return Err(ProcessControlError::ProcessExited);
        }
        if std::mem::take(&mut self.exit_on_apply) {
            self.processes.remove(process);
            self.deny_open = true;
            return Err(ProcessControlError::ProcessExited);
        }

        if std::mem::take(&mut self.fail_next_priority_apply) {
            return Err(ProcessControlError::Failed(
                "injected priority apply failure".to_owned(),
            ));
        }
        let state = self
            .processes
            .get_mut(process)
            .ok_or(ProcessControlError::ProcessExited)?;
        state.priority = self.priority_after_apply.take().unwrap_or(priority);
        self.events.push(FakeEvent::Priority(*process, priority));
        if std::mem::take(&mut self.fail_after_priority_write) {
            return Err(ProcessControlError::Failed(
                "injected failure after priority write".to_owned(),
            ));
        }
        Ok(())
    }

    fn apply_power(
        &mut self,
        process: &Self::Process,
        power: PowerThrottlingState,
    ) -> Result<(), ProcessControlError> {
        if std::mem::take(&mut self.exit_on_apply) {
            self.processes.remove(process);
            self.deny_open = true;
            return Err(ProcessControlError::ProcessExited);
        }

        if std::mem::take(&mut self.fail_next_power_apply) {
            return Err(ProcessControlError::Failed(
                "injected power apply failure".to_owned(),
            ));
        }
        let state = self
            .processes
            .get_mut(process)
            .ok_or(ProcessControlError::ProcessExited)?;
        state.power = self.power_after_apply.take().unwrap_or(power);
        self.events.push(FakeEvent::Power(*process, power));
        Ok(())
    }

    fn relinquish_priority(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        if self.fail_priority_relinquish {
            return Err(ProcessControlError::Failed(
                "injected priority relinquish failure".to_owned(),
            ));
        }
        self.events.push(FakeEvent::RelinquishPriority(
            identity.id,
            identity.creation_time,
        ));
        Ok(())
    }

    fn relinquish_power(&mut self, identity: &ProcessIdentity) -> Result<(), ProcessControlError> {
        if self.fail_power_relinquish {
            return Err(ProcessControlError::Failed(
                "injected power relinquish failure".to_owned(),
            ));
        }
        self.events.push(FakeEvent::RelinquishPower(
            identity.id,
            identity.creation_time,
        ));
        Ok(())
    }
}

fn identity(id: u32, creation_time: u64) -> ProcessIdentity {
    ProcessIdentity::new(
        id,
        format!("app{id}.exe"),
        PathBuf::from(format!(r"C:\Apps\app{id}.exe")),
        creation_time,
        Some(1),
    )
}

fn target(id: u32, creation_time: u64) -> ProcessControlTarget {
    identity(id, creation_time).target()
}

#[test]
fn stale_policy_discovery_keeps_exact_active_and_pending_identities() {
    let owner = ControlOwner::EfficiencyMode;
    let active = identity(7, 1).key();
    let stale_claim = ProcessTargetKey::new(7, 1, Path::new(r"C:\Other\app7.exe"));
    let managed_only = identity(7, 2);
    let pending = identity(8, 1);
    let mut claims = BTreeMap::from([(
        owner,
        BTreeMap::from([(active.clone(), ()), (stale_claim.clone(), ())]),
    )]);
    let managed_value = ManagedValue {
        baseline: 0,
        expected: 1,
        owner,
        process_list_efficiency: None,
        apply_sequence: 1,
        ownership: PropertyOwnership::Verified,
    };
    let managed = BTreeMap::from([
        (managed_only.clone(), managed_value.clone()),
        (pending.clone(), managed_value),
    ]);
    let pending = BTreeMap::from([(
        pending.key(),
        PendingRelease {
            owner,
            failure: release_failure_for_identity(
                &pending,
                "Power Throttling",
                ProcessControlError::Unavailable("still retrying".to_owned()),
            ),
            adaptive_restraint: None,
        },
    )]);
    let stale = stale_policy_keys(
        &claims,
        &managed,
        &pending,
        owner,
        &BTreeSet::from([active.clone()]),
    );
    assert_eq!(stale, BTreeSet::from([stale_claim, managed_only.key()]));

    remove_claim_keys(&mut claims, owner, &BTreeSet::new());
    assert_eq!(claims[&owner].len(), 2);
    remove_claim_keys(&mut claims, owner, &stale);
    assert_eq!(claims[&owner], BTreeMap::from([(active, ())]));
}

fn action_target(id: u32, creation_time: u64) -> ProcessActionTarget {
    let identity = identity(id, creation_time);
    ProcessActionTarget {
        id,
        name: identity.name,
        executable_path: identity.executable_path,
        creation_time,
        session_id: Some(1),
        is_service_account: Some(false),
    }
}

fn baseline_power() -> PowerThrottlingState {
    PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: 0,
    }
}

fn platform_with(id: u32, creation_time: u64, priority: u32) -> FakePlatform {
    let mut platform = FakePlatform::default();
    platform.processes.insert(
        id,
        FakeProcess {
            identity: identity(id, creation_time),
            priority,
            power: baseline_power(),
        },
    );
    platform
}

/// Only the controller fixture can inspect native writes or inject acquisition failures.
pub(crate) struct EfficiencyVerificationFixture(PriorityEfficiencyController<FakePlatform>);

impl EfficiencyVerificationFixture {
    pub(crate) fn new(id: u32, uncertain_opens: usize, power_unavailable: bool) -> Self {
        let mut platform = platform_with(id, 1, NORMAL_PRIORITY_CLASS);
        platform.unavailable_identity = vec![true; uncertain_opens].into();
        platform.power_unavailable = power_unavailable;
        Self(PriorityEfficiencyController::with_platform(platform))
    }

    pub(crate) fn controller(
        &mut self,
    ) -> &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform> {
        &mut self.0
    }

    pub(crate) fn assert_activity(&self, opens: usize, writes: usize) {
        assert_eq!(self.0.platform.open_sessions.len(), opens);
        assert_eq!(self.0.platform.events.len(), writes);
    }
}

fn priority_claim(
    id: u32,
    creation_time: u64,
    owner: ControlOwner,
    priority: PriorityClassValue,
) -> PriorityClassClaim {
    PriorityClassClaim {
        target: target(id, creation_time),
        owner,
        priority,
        preservation: PriorityClassPreservation::Exact,
    }
}

fn power_claim(id: u32, creation_time: u64, ignore_timer_resolution: bool) -> PowerThrottlingClaim {
    PowerThrottlingClaim {
        target: target(id, creation_time),
        owner: ControlOwner::EfficiencyMode,
        ignore_timer_resolution,
    }
}

fn efficiency_claim(id: u32, creation_time: u64) -> EfficiencyModeClaim {
    EfficiencyModeClaim {
        target: target(id, creation_time),
        owner: ControlOwner::EfficiencyMode,
        ignore_timer_resolution: false,
    }
}

fn restraint_claim(id: u32, creation_time: u64) -> PriorityClassClaim {
    let mut claim = priority_claim(
        id,
        creation_time,
        ControlOwner::AdaptiveEngine,
        PriorityClassValue::BelowNormal,
    );
    claim.preservation = PriorityClassPreservation::OnlyNormal;
    claim
}

#[test]
fn stored_priority_shadows_restraint_and_hands_back_to_it_when_released() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::AboveNormal,
            ),
            true,
        )
        .unwrap();
    assert_eq!(
        controller.adaptive_restraint_preflight(&target(7, 1), true, None, true),
        Ok(BlockedBy(ControlOwner::ProcessPriority))
    );
    assert_eq!(
        controller.apply_priority_claim(restraint_claim(7, 1), true),
        Ok(ProcessPropertyApplyOutcome::Shadowed)
    );
    assert!(controller.adaptive_restraint_processes().next().is_none());
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );

    controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert_eq!(
        controller.adaptive_restraint_processes().next(),
        Some((&identity(7, 1), AdaptiveRestraintState::Verified))
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    assert!(controller.adaptive_restraint_processes().next().is_none());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn withdrawing_one_compound_owner_never_restores_over_the_other() {
    use FakeEvent::{Power, Priority};
    for efficiency_first in [false, true] {
        let mut controller = shadowed_priority(PriorityClassValue::AboveNormal);
        assert_eq!(
            controller.adaptive_restraint_preflight(&target(7, 1), true, None, true),
            Ok(BlockedBy(ControlOwner::EfficiencyMode))
        );
        assert!(controller.platform.open_sessions.is_empty());
        let writes = |controller: &PriorityEfficiencyController<FakePlatform>| {
            controller
                .platform
                .events
                .iter()
                .copied()
                .filter(|event| matches!(event, Priority(..) | Power(..)))
                .collect::<Vec<_>>()
        };
        let restore_priority = Priority(7, NORMAL_PRIORITY_CLASS);
        let restore_power = Power(7, baseline_power());
        if efficiency_first {
            let summary = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
            assert!(summary.failures.is_empty());
            let reveal = Priority(7, ABOVE_NORMAL_PRIORITY_CLASS);
            assert_eq!(writes(&controller), [reveal, restore_power]);
            let summary = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
            assert!(summary.failures.is_empty());
            assert_eq!(
                writes(&controller),
                [reveal, restore_power, restore_priority]
            );
        } else {
            let summary = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
            assert!(summary.failures.is_empty());
            assert!(writes(&controller).is_empty());
            let summary = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
            assert!(summary.failures.is_empty());
            assert_eq!(writes(&controller), [restore_priority, restore_power]);
        }
        let process = &controller.platform.processes[&7];
        assert_eq!(process.priority, NORMAL_PRIORITY_CLASS);
        assert_eq!(process.power, baseline_power());
    }
}

#[test]
fn joint_release_uses_the_current_priority_once_and_keeps_the_baseline() {
    use PriorityClassValue::{AboveNormal, BelowNormal, Idle};
    for (old, next, separate_writes, joint_writes) in [
        (BelowNormal, Idle, 2, 0),
        (BelowNormal, AboveNormal, 2, 1),
        (Idle, AboveNormal, 1, 1),
        (Idle, Idle, 0, 0),
    ] {
        for joint in [false, true] {
            let mut controller = shadowed_priority(old);
            let claim = priority_claim(7, 1, ControlOwner::ProcessPriority, next);
            let summary = if joint {
                let mut results = ProcessPriorityResults::default();
                let summary = controller.release_efficiency_policy_except_with_process_priority(
                    &BTreeSet::new(),
                    &BTreeSet::from([claim.target.key()]),
                    |key, previous| {
                        assert_eq!(key, &claim.target.key());
                        assert_eq!(previous.priority, old);
                        Some(PriorityReplacement::Immediate(claim.clone()))
                    },
                    &mut results,
                    false,
                );
                assert_eq!(
                    results.completed[&claim.target.key()],
                    Ok(if joint_writes == 0 {
                        ProcessPropertyApplyOutcome::Unchanged
                    } else {
                        ProcessPropertyApplyOutcome::Applied
                    })
                );
                assert_eq!(controller.platform.open_sessions, [false, true]);
                summary
            } else {
                let summary =
                    controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
                controller.apply_priority_claim(claim, false).unwrap();
                assert_eq!(controller.platform.open_sessions, [true, true, false]);
                summary
            };
            assert!(summary.failures.is_empty());
            assert_eq!(summary.restored_processes, 1);
            let writes = if joint { joint_writes } else { separate_writes };
            assert_eq!(controller.platform.priority_begins, writes);
            assert_eq!(
                controller
                    .platform
                    .events
                    .iter()
                    .filter(|e| matches!(e, FakeEvent::Priority(..)))
                    .count(),
                writes
            );
            let process = &controller.platform.processes[&7];
            assert_eq!(process.priority, next.raw());
            assert_eq!(process.power, baseline_power());
            controller.release_all_priority_policy(ControlOwner::ProcessPriority);
            assert_eq!(
                controller.platform.processes[&7].priority,
                NORMAL_PRIORITY_CLASS
            );
        }
    }
}

fn shadowed_priority(old: PriorityClassValue) -> PriorityEfficiencyController<FakePlatform> {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    assert_eq!(
        controller.apply_priority_claim(
            priority_claim(7, 1, ControlOwner::ProcessPriority, old),
            true
        ),
        Ok(ProcessPropertyApplyOutcome::Shadowed)
    );
    controller.platform.events.clear();
    controller.platform.open_sessions.clear();
    controller.platform.priority_begins = 0;
    controller
}

fn withdraw_both(
    controller: &mut PriorityEfficiencyController<FakePlatform>,
    active_priority: &BTreeSet<ProcessTargetKey>,
) -> PriorityEfficiencyReleaseSummary {
    let mut results = ProcessPriorityResults::default();
    let release = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        active_priority,
        |_, _| panic!("a withdrawn priority cannot supply a replacement"),
        &mut results,
        false,
    );
    assert!(results.is_empty());
    let priority =
        controller.release_priority_policy_except(ControlOwner::ProcessPriority, active_priority);
    assert_eq!(priority.restored_processes, 0);
    assert!(priority.failures.is_empty());
    release
}

#[test]
fn joint_withdrawal_restores_directly_even_after_an_open_failure_or_pid_reuse() {
    for active in [BTreeSet::new(), BTreeSet::from([target(7, 2).key()])] {
        for denied in [false, true] {
            let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
            controller.platform.deny_open = denied;
            let release = withdraw_both(&mut controller, &active);
            assert!(controller
                .effective_priority_claim(&target(7, 1).key())
                .is_none());
            if denied {
                assert!(controller.platform.events.is_empty());
                assert_eq!(release.failures.len(), 2);
                assert_eq!(controller.efficiency_mode_release_failures().count(), 2);
                controller.platform.deny_open = false;
                controller.retry_pending_releases(controller.release_retry_at.unwrap());
            } else {
                assert_eq!(release.restored_processes, 1);
                assert!(release.failures.is_empty());
            }
            assert_eq!(
                controller.platform.events,
                [
                    FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS),
                    FakeEvent::Power(7, baseline_power()),
                ]
            );
            assert!(controller.managed_priorities.is_empty());
            assert!(controller.managed_power.is_empty());
            assert_eq!(controller.release_retry_delay(Instant::now()), None);
        }
    }
}

#[test]
fn joint_withdrawal_respects_an_external_priority_change() {
    let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
    controller.platform.processes.get_mut(&7).unwrap().priority = HIGH_PRIORITY_CLASS;
    assert!(withdraw_both(&mut controller, &BTreeSet::new())
        .failures
        .is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        HIGH_PRIORITY_CLASS
    );
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::RelinquishPriority(7, 1),
            FakeEvent::Power(7, baseline_power()),
        ]
    );
}

#[test]
fn failed_joint_commit_never_writes_the_old_priority_over_an_unconfirmed_change() {
    assert_unconfirmed_handoff(false);
}

#[test]
fn failed_joint_readback_keeps_unconfirmed_ownership_and_the_journal() {
    assert_unconfirmed_handoff(true);
}

fn assert_unconfirmed_handoff(fail_readback: bool) {
    let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
    if fail_readback {
        // The initial read and the journal recheck succeed. Both reads after the setter fail.
        controller.platform.priority_query_failures = [false, false, true, true].into();
    } else {
        controller.platform.fail_next_priority_commit = true;
    }
    let mut results = ProcessPriorityResults::default();
    let summary = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        &BTreeSet::from([target(7, 1).key()]),
        |_, old| {
            Some(PriorityReplacement::Immediate(PriorityClassClaim {
                priority: PriorityClassValue::AboveNormal,
                ..old.clone()
            }))
        },
        &mut results,
        false,
    );
    let key = target(7, 1).key();
    if fail_readback {
        assert!(matches!(
            results.completed[&key],
            Err(ProcessControlError::Recovery(_))
        ));
        assert_eq!(controller.platform.retained_intents.get(), 1);
    } else {
        assert!(matches!(
            results.completed[&key],
            Err(ProcessControlError::Failed(_))
        ));
    }
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::Priority(7, ABOVE_NORMAL_PRIORITY_CLASS),
            FakeEvent::Power(7, baseline_power()),
        ]
    );
    assert_eq!(summary.restored_processes, 0);
    assert_eq!(summary.failures.len(), 1);
    assert_eq!(controller.efficiency_mode_release_failures().count(), 1);
    assert_eq!(controller.platform.priority_begins, 1);
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
    let managed = &controller.managed_priorities[&identity(7, 1)];
    assert!(matches!(managed.ownership, PropertyOwnership::Unconfirmed));
    assert_eq!(managed.owner, ControlOwner::ProcessPriority);
    assert_eq!(managed.expected, ABOVE_NORMAL_PRIORITY_CLASS);
    assert_eq!(managed.baseline, NORMAL_PRIORITY_CLASS);
    assert!(controller.effective_priority_claim(&key).is_none());

    let due = controller.release_retry_at.unwrap();
    controller.platform.events.clear();
    controller.platform.open_sessions.clear();
    if fail_readback {
        // Unconfirmed work cannot use the verified-only helper-exit path.
        controller.platform.recovery_helper_exited = true;
        controller.retry_priority_after_helper_exit(due);
        assert!(controller.platform.events.is_empty());
        assert!(controller.platform.open_sessions.is_empty());
        assert!(controller.has_managed_state());
        assert_eq!(controller.efficiency_mode_release_failures().count(), 1);
    } else {
        // A live journal can restore the matching write after a fresh verification.
        let retry = controller
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert!(retry.failures.is_empty());
        assert_eq!(retry.restored_processes, 1);
        assert_eq!(controller.platform.open_sessions, [true]);
        assert_eq!(
            controller.platform.events,
            [FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS)]
        );
        assert_eq!(controller.platform.priority_begins, 2);
        assert!(!controller.has_managed_state());
    }
}

#[test]
fn joint_release_does_not_replace_a_pending_efficiency_release() {
    let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
    let key = target(7, 1).key();
    controller.defer_power_release(
        ControlOwner::EfficiencyMode,
        &key,
        release_failure_for_identity(
            &identity(7, 1),
            "Power Throttling",
            ProcessControlError::Unavailable("still retrying".to_owned()),
        ),
    );
    let due = controller.release_retry_at.unwrap();
    controller.platform.fail_next_power_begin = true;
    let mut results = ProcessPriorityResults::default();
    let summary = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        &BTreeSet::from([key]),
        |_, _| panic!("a pending release must use ordinary reconciliation"),
        &mut results,
        false,
    );
    assert!(results.is_empty());
    assert_eq!(summary.restored_processes, 0);
    assert_eq!(summary.failures.len(), 1);
    assert_eq!(controller.release_retry_at, Some(due));
    controller.retry_pending_releases(due);
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert_eq!(controller.release_retry_delay(due), None);
}

#[test]
fn joint_release_waits_for_a_stale_siblings_priority_failure_before_new_application() {
    let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
    let mut sibling = identity(7, 1);
    sibling.id = 8;
    let owner = ControlOwner::ProcessPriority;
    controller.platform.processes.insert(
        sibling.id,
        FakeProcess {
            identity: sibling.clone(),
            priority: NORMAL_PRIORITY_CLASS,
            power: baseline_power(),
        },
    );
    let mut claim = priority_claim(7, 1, owner, PriorityClassValue::AboveNormal);
    claim.target = sibling.target();
    controller.apply_priority_claim(claim, false).unwrap();
    controller.platform.events.clear();

    let active = BTreeSet::from([target(7, 1).key()]);
    let mut results = ProcessPriorityResults::default();
    let summary = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        &active,
        |_, previous| {
            Some(PriorityReplacement::Immediate(PriorityClassClaim {
                priority: PriorityClassValue::AboveNormal,
                ..previous.clone()
            }))
        },
        &mut results,
        false,
    );
    assert!(results.completed.is_empty());
    assert!(summary.failures.is_empty());
    assert_eq!(summary.restored_processes, 0);
    assert!(controller.platform.events.is_empty());
    controller.platform.fail_next_priority_begin = true;
    let failed = controller.release_priority_policy_except(owner, &active);
    assert_eq!(failed.failures.len(), 1);
    assert_eq!(failed.failures[0].process_id, sibling.id);
    assert!(controller.platform.events.is_empty());
    let deferred = results.deferred.remove(&target(7, 1).key()).unwrap();
    let mut release = PriorityEfficiencyReleaseSummary::default();
    assert!(controller
        .finish_deferred_priority(deferred, false, &mut release)
        .is_none());
    assert_eq!(release.restored_processes, 1);
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS),
            FakeEvent::Power(7, baseline_power()),
        ]
    );
    assert!(controller
        .effective_priority_claim(&target(7, 1).key())
        .is_none());
}

#[test]
fn suppressed_preservation_change_relinquishes_external_drift_without_replaying_the_shadow() {
    let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
    let key = target(7, 1).key();
    let mut results = ProcessPriorityResults::default();
    let mut summary = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        &BTreeSet::from([key.clone()]),
        |_, previous| {
            Some(PriorityReplacement::AfterSuppressionCheck(
                PriorityClassClaim {
                    preservation: PriorityClassPreservation::PreserveLower,
                    ..previous.clone()
                },
            ))
        },
        &mut results,
        false,
    );
    assert!(controller.platform.events.is_empty());
    controller.platform.processes.get_mut(&7).unwrap().priority = HIGH_PRIORITY_CLASS;
    let deferred = results.deferred.remove(&key).unwrap();
    assert!(controller
        .finish_deferred_priority(deferred, false, &mut summary)
        .is_none());
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::RelinquishPriority(7, 1),
            FakeEvent::Power(7, baseline_power()),
        ]
    );
    assert_eq!(summary.restored_processes, 1);
    assert!(summary.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        HIGH_PRIORITY_CLASS
    );
    assert!(controller.effective_priority_claim(&key).is_none());
    assert!(!controller.has_managed_state());
}

#[test]
fn joint_release_keeps_the_original_fallback_for_missing_or_mismatched_targets() {
    for replacement in [
        None,
        Some(priority_claim(
            7,
            2,
            ControlOwner::ProcessPriority,
            PriorityClassValue::AboveNormal,
        )),
        Some(restraint_claim(7, 1)),
    ] {
        let mut controller = shadowed_priority(PriorityClassValue::BelowNormal);
        let mut results = ProcessPriorityResults::default();
        let summary = controller.release_efficiency_policy_except_with_process_priority(
            &BTreeSet::new(),
            &BTreeSet::from([target(7, 1).key()]),
            |_, _| replacement.clone().map(PriorityReplacement::Immediate),
            &mut results,
            false,
        );
        assert!(results.is_empty());
        assert!(summary.failures.is_empty());
        assert_eq!(
            controller.platform.processes[&7].priority,
            BELOW_NORMAL_PRIORITY_CLASS
        );
        assert_eq!(controller.platform.processes[&7].power, baseline_power());
    }
}

#[test]
fn efficiency_mode_shadows_process_priority_then_reveals_lower_claims() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::AdaptiveEngine,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();

    assert_eq!(
        controller.apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::AboveNormal,
            ),
            true,
        ),
        Ok(ProcessPropertyApplyOutcome::Shadowed)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert!(controller.platform.processes[&7]
        .power
        .execution_speed_enabled());
    let summary = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert!(summary.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert_eq!(
        controller.policy_managed_process_count(ControlOwner::EfficiencyMode),
        0
    );

    controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
}

#[test]
fn process_list_action_is_immediate_then_automatic_policy_supersedes_it() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let automatic = priority_claim(
        7,
        1,
        ControlOwner::ProcessPriority,
        PriorityClassValue::Idle,
    );
    controller
        .apply_priority_claim(automatic.clone(), true)
        .unwrap();
    controller
        .apply_process_list_priority(
            &action_target(7, 1),
            ProcessPrioritySetting::AboveNormal,
            true,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );

    controller.apply_priority_claim(automatic, true).unwrap();
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    controller.shutdown().unwrap();
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn checked_process_list_priority_restores_the_original_class() {
    let mut controller = PriorityEfficiencyController::with_platform(platform_with(
        7,
        1,
        BELOW_NORMAL_PRIORITY_CLASS,
    ));
    let target = action_target(7, 1);
    let guard = Default::default();
    let choice = ProcessPrioritySetting::AboveNormal;
    assert_eq!(
        controller.restore_process_list_priority(&target, choice, true, &guard),
        Ok(false)
    );
    for priority in [ProcessPrioritySetting::Normal, choice] {
        controller
            .apply_process_list_priority(&target, priority, true, &guard)
            .unwrap();
    }
    assert_eq!(
        controller.restore_process_list_priority(
            &target,
            ProcessPrioritySetting::Normal,
            true,
            &guard
        ),
        Ok(false)
    );
    assert_eq!(
        controller.restore_process_list_priority(&target, choice, true, &guard),
        Ok(true)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.restore_process_list_priority(&target, choice, true, &guard),
        Ok(false)
    );
}

#[test]
fn checked_process_list_priority_preserves_external_values_and_reused_pids() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let target = action_target(7, 1);
    let guard = Default::default();
    let choice = ProcessPrioritySetting::AboveNormal;
    controller
        .apply_process_list_priority(&target, choice, true, &guard)
        .unwrap();
    controller.platform.processes.get_mut(&7).unwrap().priority = BELOW_NORMAL_PRIORITY_CLASS;
    assert_eq!(
        controller.restore_process_list_priority(&target, choice, true, &guard),
        Ok(false)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );

    controller
        .apply_process_list_priority(&target, choice, true, &guard)
        .unwrap();
    controller.platform.processes.get_mut(&7).unwrap().identity = identity(7, 2);
    assert_eq!(
        controller.restore_process_list_priority(&target, choice, true, &guard),
        Ok(false)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn priority_release_after_failed_begin_requires_confirmed_helper_exit_and_fresh_value() {
    let target = action_target(7, 1);
    let guard = Default::default();
    let choice = ProcessPrioritySetting::Idle;
    for (exited, drift, expected) in [
        (false, None, IDLE_PRIORITY_CLASS),
        (true, None, NORMAL_PRIORITY_CLASS),
        (
            true,
            Some(BELOW_NORMAL_PRIORITY_CLASS),
            BELOW_NORMAL_PRIORITY_CLASS,
        ),
    ] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        controller
            .apply_process_list_priority(&target, choice, true, &guard)
            .unwrap();
        controller.platform.recovery_helper_exited = exited;
        controller.platform.fail_next_priority_begin = true;
        controller.platform.priority_drift_on_begin_failure = drift;
        let result = controller.restore_process_list_priority(&target, choice, true, &guard);
        if exited {
            assert_eq!(result, Ok(drift.is_none()));
        } else {
            assert!(result.is_err());
        }
        assert_eq!(controller.platform.processes[&7].priority, expected);
    }
}

#[test]
fn dead_helper_priority_release_retries_only_while_its_last_write_is_owned() {
    let target = action_target(7, 1);
    let guard = Default::default();
    let choice = ProcessPrioritySetting::Idle;
    for (readback, read_fails) in [
        (BELOW_NORMAL_PRIORITY_CLASS, false),
        (IDLE_PRIORITY_CLASS, false),
        (IDLE_PRIORITY_CLASS, true),
    ] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        controller
            .apply_process_list_priority(&target, choice, true, &guard)
            .unwrap();
        controller.platform.recovery_helper_exited = true;
        controller.platform.fail_next_priority_begin = true;
        controller.platform.priority_after_apply = Some(readback);
        controller.platform.priority_query_failures = [false, false, read_fails].into();
        assert!(controller
            .restore_process_list_priority(&target, choice, true, &guard)
            .is_err());

        let ownership_lost = readback == BELOW_NORMAL_PRIORITY_CLASS;
        controller.platform.processes.get_mut(&7).unwrap().priority = IDLE_PRIORITY_CLASS;
        controller.platform.fail_next_priority_begin = true;
        let retries = controller.retry_pending_releases(controller.release_retry_at.unwrap());
        if ownership_lost {
            assert_eq!(retries.other.failures.len(), 1);
            assert_eq!(
                controller.platform.processes[&7].priority,
                IDLE_PRIORITY_CLASS
            );
            assert!(controller.has_managed_state());

            controller.platform.processes.get_mut(&7).unwrap().priority = NORMAL_PRIORITY_CLASS;
            controller.platform.fail_priority_relinquish = true;
            let retries = controller.retry_pending_releases(controller.release_retry_at.unwrap());
            assert!(retries.other.failures.is_empty());
            assert_eq!(retries.other.restored_processes, 0);
        } else {
            assert!(retries.other.failures.is_empty());
            assert_eq!(retries.other.restored_processes, 1);
        }
        assert!(!controller.has_managed_state());
        assert_eq!(
            controller
                .platform
                .events
                .iter()
                .filter(|event| **event == FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS))
                .count(),
            if ownership_lost { 1 } else { 2 }
        );
    }
}

#[test]
fn dead_helper_power_release_requires_committed_ownership() {
    for (exited, committed) in [(false, true), (true, false), (true, true)] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        controller.platform.fail_next_power_commit = !committed;
        assert_eq!(
            controller
                .apply_effective_power(power_claim(7, 1, false), true)
                .is_ok(),
            committed
        );
        controller.platform.recovery_helper_exited = exited;
        controller.platform.fail_next_power_begin = true;
        let restored = exited && committed;
        assert_eq!(controller.shutdown().is_ok(), restored);
        assert_eq!(
            controller.platform.processes[&7].power,
            if restored {
                baseline_power()
            } else {
                baseline_power().with_efficiency_enabled(false)
            }
        );
        assert_eq!(controller.has_managed_state(), !restored);
        if restored {
            assert!(controller
                .apply_effective_power(power_claim(7, 1, false), true)
                .is_err());
            assert_eq!(controller.platform.processes[&7].power, baseline_power());
        }
    }
}

#[test]
fn dead_helper_power_release_preserves_observed_drift_after_rebound() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.recovery_helper_exited = true;
    let foreign = PowerThrottlingState {
        control_mask: 0,
        ..baseline_power()
    };
    controller.platform.power_after_apply = Some(foreign);
    assert!(controller.shutdown().is_err());
    assert_eq!(controller.platform.processes[&7].power, foreign);
    controller.platform.processes.get_mut(&7).unwrap().power =
        baseline_power().with_efficiency_enabled(false);
    controller.platform.events.clear();
    assert!(controller.shutdown().is_err());
    assert!(controller.platform.events.is_empty());
}

#[test]
fn checked_efficiency_mode_restores_both_original_properties() {
    for initially_enabled in [false, true] {
        let priority = if initially_enabled {
            IDLE_PRIORITY_CLASS
        } else {
            ABOVE_NORMAL_PRIORITY_CLASS
        };
        let power = if initially_enabled {
            baseline_power().with_execution_speed_enabled()
        } else {
            baseline_power()
        };
        let mut platform = platform_with(7, 1, priority);
        platform.processes.get_mut(&7).unwrap().power = power;
        let mut controller = PriorityEfficiencyController::with_platform(platform);
        let target = action_target(7, 1);
        let guard = Default::default();
        let choice = !initially_enabled;
        assert_eq!(
            controller.restore_process_list_efficiency_mode(
                &target,
                initially_enabled,
                true,
                &guard
            ),
            Ok(false)
        );
        controller
            .apply_process_list_efficiency_mode(&target, choice, true, &guard)
            .unwrap();
        let changed_priority = controller.platform.processes[&7].priority;
        let changed_power = controller.platform.processes[&7].power;
        assert_eq!(
            efficiency_mode_enabled(changed_priority, changed_power),
            choice
        );

        controller.platform.fail_next_priority_apply = true;
        assert!(controller
            .restore_process_list_efficiency_mode(&target, choice, true, &guard)
            .is_err());
        assert_eq!(controller.platform.processes[&7].priority, changed_priority);
        assert_eq!(controller.platform.processes[&7].power, changed_power);
        assert_eq!(
            controller.restore_process_list_efficiency_mode(&target, choice, true, &guard),
            Ok(true)
        );
        assert_eq!(controller.platform.processes[&7].priority, priority);
        assert_eq!(controller.platform.processes[&7].power, power);
        assert!(!controller.has_managed_state());
    }
}

#[test]
fn incomplete_efficiency_undo_retries_both_owned_properties() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let target = action_target(7, 1);
    let guard = Default::default();
    controller
        .apply_process_list_efficiency_mode(&target, true, true, &guard)
        .unwrap();

    controller.platform.fail_next_power_commit = true;
    assert!(controller
        .restore_process_list_efficiency_mode(&target, true, true, &guard)
        .is_err());
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());

    let now = Instant::now();
    let wait = controller.release_retry_delay(now).expect("queued undo");
    let retries = controller.retry_pending_releases(now + wait);
    assert!(retries.other.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert!(!controller.has_managed_state());
}

#[test]
fn checked_efficiency_mode_and_standalone_priority_revert_their_owned_changes() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let target = action_target(7, 1);
    let guard = Default::default();
    let idle = ProcessPrioritySetting::Idle;
    controller
        .apply_process_list_efficiency_mode(&target, true, true, &guard)
        .unwrap();
    assert_eq!(
        controller.restore_process_list_priority(&target, idle, true, &guard),
        Ok(false)
    );
    assert_eq!(
        controller.restore_process_list_efficiency_mode(&target, true, true, &guard),
        Ok(true)
    );

    controller
        .apply_process_list_priority(&target, idle, true, &guard)
        .unwrap();
    controller
        .apply_process_list_efficiency_mode(&target, true, true, &guard)
        .unwrap();
    assert_eq!(
        controller.restore_process_list_efficiency_mode(&target, true, true, &guard),
        Ok(true)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert_eq!(
        controller.restore_process_list_priority(&target, idle, true, &guard),
        Ok(true)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn checked_efficiency_mode_preserves_an_external_priority_change() {
    let power = baseline_power().with_execution_speed_enabled();
    let mut platform = platform_with(7, 1, IDLE_PRIORITY_CLASS);
    platform.processes.get_mut(&7).unwrap().power = power;
    let mut controller = PriorityEfficiencyController::with_platform(platform);
    let target = action_target(7, 1);
    let guard = Default::default();
    controller
        .apply_process_list_efficiency_mode(&target, false, true, &guard)
        .unwrap();
    controller.platform.processes.get_mut(&7).unwrap().priority = ABOVE_NORMAL_PRIORITY_CLASS;
    assert_eq!(
        controller.restore_process_list_efficiency_mode(&target, false, true, &guard),
        Ok(true)
    );
    let process = &controller.platform.processes[&7];
    assert_eq!(process.priority, ABOVE_NORMAL_PRIORITY_CLASS);
    assert_eq!(process.power, power);
    assert!(!controller.has_managed_state());
}

#[test]
fn reguarding_process_list_priority_and_power_retries_only_the_guarded_instance() {
    let guard = crate::config::ProcessGuardSettings::default();
    let mut allowed = guard.clone();
    allowed.set_enabled("audiodg.exe", false);
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    let mut guarded = action_target(8, 1);
    guarded.name = "audiodg.exe".into();
    guarded.executable_path = PathBuf::from(r"C:\Fixture\audiodg.exe");
    platform.processes.insert(
        guarded.id,
        FakeProcess {
            identity: ProcessIdentity::new(
                guarded.id,
                guarded.name.clone(),
                guarded.executable_path.clone(),
                guarded.creation_time,
                guarded.session_id,
            ),
            priority: NORMAL_PRIORITY_CLASS,
            power: baseline_power(),
        },
    );
    let mut controller = PriorityEfficiencyController::with_platform(platform);
    controller
        .apply_process_list_priority(
            &action_target(7, 1),
            ProcessPrioritySetting::AboveNormal,
            true,
            &allowed,
        )
        .unwrap();
    controller
        .apply_process_list_efficiency_mode(&guarded, true, true, &allowed)
        .unwrap();
    assert_eq!(
        controller.platform.processes[&8].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(
        controller
            .release_guarded_process_list(&allowed)
            .restored_processes,
        0
    );
    controller.platform.deny_open = true;
    assert_eq!(
        controller
            .release_guarded_process_list(&guard)
            .failures
            .len(),
        2
    );
    let now = Instant::now();
    let delay = controller.release_retry_delay(now).unwrap();
    controller.platform.deny_open = false;
    let retries = controller.retry_pending_releases(now + delay);
    assert!(retries.other.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&8].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&8].power, baseline_power());
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn process_list_priority_yields_restraint_for_the_current_target_episode() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let restraint = restraint_claim(7, 1);
    assert_eq!(
        controller.adaptive_restraint_preflight(&restraint.target, true, None, true),
        Ok(Eligible)
    );
    assert_eq!(
        controller.apply_priority_claim(restraint.clone(), true),
        Ok(ProcessPropertyApplyOutcome::Applied)
    );
    controller
        .apply_process_list_priority(
            &action_target(7, 1),
            ProcessPrioritySetting::Normal,
            true,
            &Default::default(),
        )
        .unwrap();
    controller.reconcile_adaptive_restraint_targets(
        &BTreeSet::new(),
        &BTreeSet::from([restraint.target.key()]),
    );
    assert_eq!(
        controller.adaptive_restraint_preflight(&restraint.target, true, None, true),
        Ok(Ineligible)
    );
    assert_eq!(
        controller.apply_priority_claim(restraint.clone(), true),
        Ok(ProcessPropertyApplyOutcome::Preserved)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );

    controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(
        controller.apply_priority_claim(restraint, true),
        Ok(ProcessPropertyApplyOutcome::Applied)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn choosing_the_current_restrained_priority_holds_it_until_exit() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(restraint_claim(7, 1), true)
        .unwrap();
    assert_eq!(
        controller.apply_process_list_priority(
            &action_target(7, 1),
            ProcessPrioritySetting::BelowNormal,
            true,
            &Default::default()
        ),
        Ok(ProcessPropertyApplyOutcome::Unchanged)
    );
    assert!(controller.adaptive_restraint_processes().next().is_none());
    controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    controller.shutdown().unwrap();
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn restraint_audit_distinguishes_uncertain_apply_from_pending_restore() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let process = identity(7, 1);
    controller.platform.priority_query_failures = VecDeque::from([false, false, true, true]);
    assert!(controller
        .apply_priority_claim(restraint_claim(7, 1), true)
        .is_err());
    assert_eq!(
        controller
            .adaptive_restraint_processes()
            .collect::<Vec<_>>(),
        [(&process, AdaptiveRestraintState::ConfirmationPending)]
    );

    controller.platform.deny_open = true;
    let released = controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    assert_eq!(released.failures.len(), 1);
    assert_eq!(
        controller
            .adaptive_restraint_processes()
            .collect::<Vec<_>>(),
        [(&process, AdaptiveRestraintState::RestorationPending)]
    );

    controller.platform.deny_open = false;
    let retries = controller.retry_pending_releases(controller.release_retry_at.unwrap());
    assert!(retries.other.failures.is_empty());
    assert!(controller.adaptive_restraint_processes().next().is_none());
}

#[test]
fn restraint_does_not_write_a_priority_class_other_than_normal() {
    for original in [
        IDLE_PRIORITY_CLASS,
        BELOW_NORMAL_PRIORITY_CLASS,
        ABOVE_NORMAL_PRIORITY_CLASS,
        HIGH_PRIORITY_CLASS,
        REALTIME_PRIORITY_CLASS,
    ] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, original));
        assert_eq!(
            controller.adaptive_restraint_preflight(&target(7, 1), true, None, true),
            Ok(Ineligible)
        );
        assert_eq!(
            controller.apply_priority_claim(restraint_claim(7, 1), true),
            Ok(ProcessPropertyApplyOutcome::Preserved),
        );
        assert_eq!(controller.platform.processes[&7].priority, original);
        assert_eq!(
            controller.policy_managed_process_count(ControlOwner::AdaptiveEngine),
            0
        );
    }
}

#[test]
fn opt_in_restraint_lowers_known_priority_and_restores_the_exact_baseline() {
    for original in [
        NORMAL_PRIORITY_CLASS,
        ABOVE_NORMAL_PRIORITY_CLASS,
        HIGH_PRIORITY_CLASS,
        BELOW_NORMAL_PRIORITY_CLASS,
        IDLE_PRIORITY_CLASS,
        REALTIME_PRIORITY_CLASS,
        0,
    ] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, original));
        let mut claim = restraint_claim(7, 1);
        claim.preservation = PriorityClassPreservation::LowerKnownClass;
        let target = claim.target.clone();
        let can_lower = [
            NORMAL_PRIORITY_CLASS,
            ABOVE_NORMAL_PRIORITY_CLASS,
            HIGH_PRIORITY_CLASS,
        ]
        .contains(&original);

        assert_eq!(
            controller.adaptive_restraint_preflight(&target, true, Some(claim.priority), false),
            Ok(if can_lower { Eligible } else { Ineligible })
        );
        assert_eq!(
            controller.adaptive_restraint_preflight(&target, true, None, false),
            Ok(if original != REALTIME_PRIORITY_CLASS && original != 0 {
                Eligible
            } else {
                Ineligible
            })
        );
        assert_eq!(
            controller.apply_priority_claim(claim.clone(), true),
            Ok(if can_lower {
                ProcessPropertyApplyOutcome::Applied
            } else {
                ProcessPropertyApplyOutcome::Preserved
            })
        );
        if can_lower {
            assert_eq!(
                controller.adaptive_restraint_processes().next(),
                Some((&identity(7, 1), AdaptiveRestraintState::Verified))
            );
            assert_eq!(
                controller.adaptive_restraint_preflight(&target, true, Some(claim.priority), true),
                Ok(if original == NORMAL_PRIORITY_CLASS {
                    Eligible
                } else {
                    Ineligible
                })
            );
        } else {
            assert!(controller.adaptive_restraint_processes().next().is_none());
        }
        controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
        assert_eq!(controller.platform.processes[&7].priority, original);
    }
}

#[test]
fn external_priority_change_yields_until_the_current_qualification_ends() {
    for change_after_preflight in [false, true] {
        let mut controller = PriorityEfficiencyController::with_platform(platform_with(
            7,
            1,
            ABOVE_NORMAL_PRIORITY_CLASS,
        ));
        let mut claim = restraint_claim(7, 1);
        claim.preservation = PriorityClassPreservation::LowerKnownClass;
        assert_eq!(
            controller.apply_priority_claim(claim.clone(), true),
            Ok(ProcessPropertyApplyOutcome::Applied)
        );

        let check = |controller: &mut PriorityEfficiencyController<_>| {
            controller.adaptive_restraint_preflight(
                &claim.target,
                true,
                Some(claim.priority),
                false,
            )
        };
        if change_after_preflight {
            assert_eq!(check(&mut controller), Ok(Eligible));
        }
        controller.platform.processes.get_mut(&7).unwrap().priority = HIGH_PRIORITY_CLASS;
        if change_after_preflight {
            assert_eq!(
                controller.apply_priority_claim(claim.clone(), true),
                Ok(ProcessPropertyApplyOutcome::Preserved)
            );
        } else {
            assert_eq!(check(&mut controller), Ok(Ineligible));
        }

        let release = controller.reconcile_adaptive_restraint_targets(
            &BTreeSet::new(),
            &BTreeSet::from([claim.target.key()]),
        );
        assert!(release.failures.is_empty());
        assert_eq!(
            controller.platform.processes[&7].priority,
            HIGH_PRIORITY_CLASS
        );
        assert!(controller.adaptive_restraint_processes().next().is_none());
        assert_eq!(check(&mut controller), Ok(Ineligible));

        controller.reconcile_adaptive_restraint_targets(&BTreeSet::new(), &BTreeSet::new());
        assert_eq!(check(&mut controller), Ok(Eligible));
    }
}

#[test]
fn idle_restraint_remains_eligible_and_verified_until_restored() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let process = identity(7, 1);
    let mut claim = restraint_claim(7, 1);
    let target = claim.target.clone();

    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Eligible)
    );
    assert_eq!(
        controller.apply_priority_claim(claim.clone(), true),
        Ok(ProcessPropertyApplyOutcome::Applied)
    );
    claim.priority = PriorityClassValue::Idle;
    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Eligible)
    );
    assert_eq!(
        controller.apply_priority_claim(claim, true),
        Ok(ProcessPropertyApplyOutcome::Applied)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Eligible)
    );
    assert_eq!(
        controller
            .adaptive_restraint_processes()
            .collect::<Vec<_>>(),
        [(&process, AdaptiveRestraintState::Verified)],
    );

    controller.platform.deny_open = true;
    assert_eq!(
        controller
            .release_all_priority_policy(ControlOwner::AdaptiveEngine)
            .failures
            .len(),
        1
    );
    controller.platform.deny_open = false;
    assert!(controller.adaptive_restraint_restore_pending(
        target.id,
        target.creation_time,
        &target.executable_path
    ));
    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Ineligible)
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );

    let retries = controller.retry_pending_releases(controller.release_retry_at.unwrap());
    assert!(retries.other.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert!(controller.adaptive_restraint_processes().next().is_none());
    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Eligible)
    );

    controller.platform.processes.get_mut(&7).unwrap().priority = IDLE_PRIORITY_CLASS;
    assert_eq!(
        controller.adaptive_restraint_preflight(&target, true, None, true),
        Ok(Ineligible)
    );
}

#[test]
fn unavailable_power_state_does_not_block_an_independent_priority_claim() {
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    platform.power_unavailable = true;
    let mut controller = PriorityEfficiencyController::with_platform(platform);

    assert!(matches!(
        controller.apply_effective_power(power_claim(7, 1, false), true,),
        Err(ProcessControlError::Unavailable(_))
    ));
    assert_eq!(
        controller
            .apply_priority_claim(
                priority_claim(
                    7,
                    1,
                    ControlOwner::AdaptiveEngine,
                    PriorityClassValue::BelowNormal,
                ),
                true,
            )
            .unwrap(),
        ProcessPropertyApplyOutcome::Applied
    );
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn compound_exit_cancels_priority_without_another_power_write_and_retries_cleanup() {
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    platform.exit_on_priority_apply = true;
    platform.power_commit_failures = VecDeque::from([false, false]);
    let mut controller = PriorityEfficiencyController::with_platform(platform);

    assert_eq!(
        controller.apply_efficiency_claim(efficiency_claim(7, 1), true),
        Err(ProcessControlError::ProcessExited)
    );
    assert_eq!(controller.platform.retained_intents.get(), 0);
    assert_eq!(controller.platform.power_commit_failures.len(), 1);
    assert!(controller.managed_priorities.is_empty());

    controller.platform.fail_power_relinquish = true;
    assert!(controller.shutdown().is_err());
    assert!(controller.managed_power.contains_key(&identity(7, 1)));
    controller.platform.fail_power_relinquish = false;
    controller.shutdown().unwrap();
    assert!(!controller.has_managed_state());
    assert_eq!(
        controller.platform.events.last(),
        Some(&FakeEvent::RelinquishPower(7, 1))
    );
}

#[test]
fn compound_priority_failure_rolls_power_back_and_leaves_no_owner() {
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    platform.fail_next_priority_apply = true;
    let mut controller = PriorityEfficiencyController::with_platform(platform);

    assert!(controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .is_err());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert!(!controller.has_managed_state());
    assert!(controller
        .priority_claims
        .get(&ControlOwner::EfficiencyMode)
        .is_none_or(BTreeMap::is_empty));
    assert!(controller
        .power_claims
        .get(&ControlOwner::EfficiencyMode)
        .is_none_or(BTreeMap::is_empty));
}

#[test]
fn compound_commit_failure_retains_both_verified_properties_and_baselines() {
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    platform.fail_next_priority_commit = true;
    let mut controller = PriorityEfficiencyController::with_platform(platform);

    assert!(controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .is_err());
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    let desired_power = baseline_power().with_efficiency_enabled(false);
    assert_eq!(controller.platform.processes[&7].power, desired_power);
    assert!(!controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPriority(7, 1)));
    let process = identity(7, 1);
    assert_eq!(
        controller.managed_priorities[&process].baseline,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_priorities[&process].expected,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_power[&process].baseline,
        baseline_power()
    );
    assert_eq!(controller.managed_power[&process].expected, desired_power);
    let released = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert!(released.failures.is_empty());
    assert_eq!(released.restored_processes, 1);
    assert!(!controller.has_managed_state());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
}

#[test]
fn compound_commit_failure_preserves_prior_priority_and_power_baselines() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::AdaptiveEngine,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.events.clear();
    controller.platform.fail_next_priority_commit = true;
    let mut efficiency = efficiency_claim(7, 1);
    efficiency.ignore_timer_resolution = true;
    assert!(controller.apply_efficiency_claim(efficiency, true).is_err());

    let process = identity(7, 1);
    let desired_power = baseline_power().with_efficiency_enabled(true);
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, desired_power);
    assert_eq!(
        controller.managed_priorities[&process].baseline,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_priorities[&process].expected,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_power[&process].baseline,
        baseline_power()
    );
    assert_eq!(controller.managed_power[&process].expected, desired_power);
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::Power(7, desired_power),
            FakeEvent::Priority(7, IDLE_PRIORITY_CLASS)
        ]
    );
    controller.shutdown().unwrap();
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
}

#[test]
fn power_commit_failure_preserves_the_prior_power_baseline() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.events.clear();
    controller.platform.fail_next_power_commit = true;
    assert!(controller
        .apply_effective_power(power_claim(7, 1, true), true)
        .is_err());
    let desired_power = baseline_power().with_efficiency_enabled(true);
    let process = identity(7, 1);
    assert_eq!(controller.platform.processes[&7].power, desired_power);
    assert_eq!(
        controller.managed_power[&process].baseline,
        baseline_power()
    );
    assert_eq!(controller.managed_power[&process].expected, desired_power);
    assert_eq!(
        controller.platform.events,
        [FakeEvent::Power(7, desired_power)]
    );
    controller.shutdown().unwrap();
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
}

#[test]
fn uncertain_priority_compensation_keeps_both_compound_baselines() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::AdaptiveEngine,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.events.clear();
    controller.platform.priority_query_failures = VecDeque::from([false, false, true, true]);
    let mut efficiency = efficiency_claim(7, 1);
    efficiency.ignore_timer_resolution = true;
    assert!(controller.apply_efficiency_claim(efficiency, true).is_err());

    let process = identity(7, 1);
    let desired_power = baseline_power().with_efficiency_enabled(true);
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, desired_power);
    assert_eq!(
        controller.managed_priorities[&process].baseline,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_priorities[&process].expected,
        IDLE_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_power[&process].baseline,
        baseline_power()
    );
    assert_eq!(controller.managed_power[&process].expected, desired_power);
    assert_eq!(controller.platform.retained_intents.get(), 1);
    assert_eq!(
        controller.platform.events,
        [
            FakeEvent::Power(7, desired_power),
            FakeEvent::Priority(7, IDLE_PRIORITY_CLASS)
        ]
    );
}

#[test]
fn priority_release_does_not_write_after_drift_during_journal_begin() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    let target = action_target(7, 1);
    let choice = ProcessPrioritySetting::Idle;
    controller
        .apply_process_list_priority(&target, choice, true, &Default::default())
        .unwrap();
    controller.platform.events.clear();
    controller.platform.priority_drift_on_begin = Some(ABOVE_NORMAL_PRIORITY_CLASS);

    assert!(controller
        .restore_process_list_priority(&target, choice, true, &Default::default())
        .is_err());
    assert!(controller.platform.events.is_empty());
    assert_eq!(controller.platform.relinquished_intents.get(), 1);
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn adaptive_priority_yields_after_observing_an_external_value_during_apply() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller.platform.priority_after_apply = Some(ABOVE_NORMAL_PRIORITY_CLASS);
    let claim = || {
        priority_claim(
            7,
            1,
            ControlOwner::AdaptiveEngine,
            PriorityClassValue::BelowNormal,
        )
    };
    assert!(controller.apply_priority_claim(claim(), true).is_err());
    controller.platform.events.clear();

    assert_eq!(
        controller.apply_priority_claim(claim(), true),
        Ok(ProcessPropertyApplyOutcome::Preserved)
    );
    assert!(controller.platform.events.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn journaled_priority_break_preserves_the_third_value_and_blocks_a_rebound() {
    for fail_forget in [false, true] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        let owner = ControlOwner::ProcessPriority;
        controller
            .apply_priority_claim(
                priority_claim(7, 1, owner, PriorityClassValue::BelowNormal),
                true,
            )
            .unwrap();
        controller.platform.events.clear();
        controller.platform.priority_after_apply = Some(ABOVE_NORMAL_PRIORITY_CLASS);
        controller.platform.fail_priority_relinquish = fail_forget;
        assert!(controller
            .apply_priority_claim(priority_claim(7, 1, owner, PriorityClassValue::Idle), true)
            .is_err());
        assert_eq!(
            controller.platform.processes[&7].priority,
            ABOVE_NORMAL_PRIORITY_CLASS
        );
        assert_eq!(
            controller.platform.events,
            [FakeEvent::Priority(7, IDLE_PRIORITY_CLASS)]
        );
        assert_eq!(controller.platform.relinquished_intents.get(), 1);
        assert_eq!(
            controller.managed_priorities.contains_key(&identity(7, 1)),
            fail_forget
        );
        controller.platform.processes.get_mut(&7).unwrap().priority = BELOW_NORMAL_PRIORITY_CLASS;
        controller.platform.fail_priority_relinquish = false;
        controller.platform.events.clear();
        assert!(controller
            .release_all_priority_policy(owner)
            .failures
            .is_empty());
        assert!(controller
            .platform
            .events
            .iter()
            .all(|event| matches!(event, FakeEvent::RelinquishPriority(..))));
        assert_eq!(
            controller.platform.processes[&7].priority,
            BELOW_NORMAL_PRIORITY_CLASS
        );
    }
}

#[test]
fn journaled_power_break_preserves_the_third_value_without_compensating() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.events.clear();
    let foreign = PowerThrottlingState {
        control_mask: 0,
        ..baseline_power()
    };
    controller.platform.power_after_apply = Some(foreign);
    assert!(controller
        .apply_effective_power(power_claim(7, 1, true), true)
        .is_err());
    assert_eq!(controller.platform.processes[&7].power, foreign);
    assert_eq!(
        controller.platform.events,
        [FakeEvent::Power(
            7,
            baseline_power().with_efficiency_enabled(true)
        )]
    );
    assert_eq!(controller.platform.relinquished_intents.get(), 1);
    assert!(controller.managed_power.is_empty());
}

#[test]
fn compound_rollback_commit_failure_tracks_the_verified_rollback_target() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::AdaptiveEngine,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller
        .apply_effective_power(power_claim(7, 1, false), true)
        .unwrap();
    controller.platform.events.clear();
    controller.platform.fail_next_priority_apply = true;
    controller.platform.power_commit_failures = VecDeque::from([false, true]);
    let mut efficiency = efficiency_claim(7, 1);
    efficiency.ignore_timer_resolution = true;
    assert!(controller.apply_efficiency_claim(efficiency, true).is_err());
    let process = identity(7, 1);
    let previous_power = baseline_power().with_efficiency_enabled(false);
    assert_eq!(controller.platform.processes[&7].power, previous_power);
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.managed_power[&process].baseline,
        baseline_power()
    );
    assert_eq!(controller.managed_power[&process].expected, previous_power);
    assert_eq!(
        controller.managed_priorities[&process].baseline,
        NORMAL_PRIORITY_CLASS
    );
    assert!(!controller.platform.events.iter().any(|event| matches!(
        event,
        FakeEvent::RelinquishPower(..) | FakeEvent::RelinquishPriority(..)
    )));
    controller.shutdown().unwrap();
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn external_break_is_relinquished_without_overwriting_either_property() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    let external_power = PowerThrottlingState {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        state_mask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    };
    let process = controller.platform.processes.get_mut(&7).unwrap();
    process.priority = ABOVE_NORMAL_PRIORITY_CLASS;
    process.power = external_power;

    controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, external_power);
    assert!(controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPriority(7, 1)));
    assert!(controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPower(7, 1)));
    assert!(!controller.has_managed_state());
}

#[test]
fn pid_reuse_relinquishes_the_old_identity_before_mutating_the_new_process() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    controller.platform.processes.insert(
        7,
        FakeProcess {
            identity: identity(7, 2),
            priority: NORMAL_PRIORITY_CLASS,
            power: baseline_power(),
        },
    );

    controller
        .apply_efficiency_claim(efficiency_claim(7, 2), true)
        .unwrap();
    assert!(controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPriority(7, 1)));
    assert!(controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPower(7, 1)));
    assert_eq!(
        controller.platform.processes[&7].priority,
        IDLE_PRIORITY_CLASS
    );
}

#[test]
fn session_metadata_drift_does_not_create_a_second_process_identity() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller
        .platform
        .processes
        .get_mut(&7)
        .unwrap()
        .identity
        .session_id = None;
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();

    assert_eq!(controller.managed_priorities.len(), 1);
    assert!(!controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPriority(7, 1)));
}

#[test]
fn shutdown_keeps_confirmed_exit_when_reopening_is_denied() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller.platform.exit_on_apply = true;
    assert!(controller.shutdown().is_ok());
    assert!(!controller.has_managed_state());
    assert_eq!(controller.platform.retained_intents.get(), 0);
}

#[test]
fn release_commit_failure_keeps_the_verified_baseline_and_relinquishes() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller.platform.fail_next_priority_commit = true;

    let summary = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert!(summary.failures.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert!(controller
        .platform
        .events
        .contains(&FakeEvent::RelinquishPriority(7, 1)));
    assert!(!controller.has_managed_state());
}

#[test]
fn shutdown_restores_priority_and_power_in_reverse_application_order() {
    let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
    platform.processes.insert(
        8,
        FakeProcess {
            identity: identity(8, 1),
            priority: NORMAL_PRIORITY_CLASS,
            power: baseline_power(),
        },
    );
    let mut controller = PriorityEfficiencyController::with_platform(platform);
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    controller
        .apply_priority_claim(
            priority_claim(
                8,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::BelowNormal,
            ),
            true,
        )
        .unwrap();
    controller.shutdown().unwrap();

    let tail = &controller.platform.events[controller.platform.events.len() - 3..];
    assert_eq!(
        tail,
        &[
            FakeEvent::Priority(8, NORMAL_PRIORITY_CLASS),
            FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS),
            FakeEvent::Power(7, baseline_power()),
        ]
    );
}

pub(crate) fn with_disposable_priority_process(
    verify_service_guard: impl FnOnce(
        &mut PriorityEfficiencyController,
        &ProcessActionTarget,
        ProcessPrioritySetting,
    ) -> Result<(), String>,
) -> Result<(), String> {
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
        .args(["-t", "127.0.0.1"])
        .creation_flags(
            windows_sys::Win32::System::Threading::CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS,
        )
        .spawn()
        .map_err(|error| format!("Could not start disposable process: {error}"))?;
    let child = DisposableProcess(child);
    let deadline = Instant::now() + Duration::from_secs(2);
    let target = loop {
        match crate::foreground::capture_process_action_target(child.0.id(), &executable_path, true)
        {
            Ok(target) => break target,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let baseline_priority =
        current_process_priority(&target, true).map_err(|error| error.to_string())?;
    let baseline_efficiency =
        current_efficiency_mode(&target, true).map_err(|error| error.to_string())?;
    let expected_efficiency = !baseline_efficiency;
    let mut controller = PriorityEfficiencyController::default();
    let guard = Default::default();

    verify_service_guard(&mut controller, &target, baseline_priority)?;
    verify_live_adaptive_restraint_power(&mut controller, &target)?;

    let process =
        open_process_for_property_query(&target, true).map_err(|error| error.to_string())?;
    let baseline_power = controller
        .platform
        .query_power(&process)
        .map_err(|error| error.to_string())?;
    let priority = if baseline_priority == ProcessPrioritySetting::AboveNormal {
        ProcessPrioritySetting::BelowNormal
    } else {
        ProcessPrioritySetting::AboveNormal
    };
    controller
        .apply_process_list_priority(&target, priority, true, &guard)
        .map_err(|error| error.to_string())?;
    assert_eq!(
        current_process_priority(&target, true).map_err(|error| error.to_string())?,
        priority
    );
    assert!(controller
        .restore_process_list_priority(&target, priority, true, &guard)
        .map_err(|error| error.to_string())?);
    assert_eq!(
        current_process_priority(&target, true).map_err(|error| error.to_string())?,
        baseline_priority
    );

    controller
        .apply_process_list_efficiency_mode(&target, expected_efficiency, true, &guard)
        .map_err(|error| error.to_string())?;
    assert_eq!(
        current_efficiency_mode(&target, true).map_err(|error| error.to_string())?,
        expected_efficiency
    );
    assert!(controller
        .restore_process_list_efficiency_mode(&target, expected_efficiency, true, &guard)
        .map_err(|error| error.to_string())?);
    assert_eq!(
        current_process_priority(&target, true).map_err(|error| error.to_string())?,
        baseline_priority
    );
    assert_eq!(
        controller
            .platform
            .query_power(&process)
            .map_err(|error| error.to_string())?,
        baseline_power
    );
    controller
        .apply_process_list_efficiency_mode(&target, expected_efficiency, true, &guard)
        .map_err(|error| error.to_string())?;
    controller.shutdown()?;
    assert_eq!(
        current_process_priority(&target, true).map_err(|error| error.to_string())?,
        baseline_priority
    );
    assert_eq!(
        current_efficiency_mode(&target, true).map_err(|error| error.to_string())?,
        baseline_efficiency
    );
    Ok(())
}

pub(crate) fn with_guarded_efficiency_process(
    verify: impl FnOnce(
        crate::foreground::ProcessInfo,
        &ProcessActionTarget,
        (u32, PowerThrottlingState),
        &dyn Fn() -> (u32, PowerThrottlingState),
    ),
) {
    crate::control::process_guard_fixture::with_guarded_process(
        "efficiency",
        |observed, image, _| {
            let name = observed.name.as_str();
            let readback =
                crate::platform::windows::process::open_safety_only(observed.id).unwrap();
            let read_state = || {
                (
                    windows_priority_efficiency::query_priority(&readback).unwrap(),
                    windows_priority_efficiency::query_power(&readback).unwrap(),
                )
            };

            let baseline = read_state();
            let mut target = ProcessActionTarget {
                id: observed.id,
                name: name.to_owned(),
                executable_path: image.to_path_buf(),
                creation_time: observed.creation_time.unwrap(),
                session_id: observed.session_id,
                is_service_account: observed.is_service_account,
            };
            assert_eq!(
                current_process_priority(&target, true).unwrap(),
                PriorityClassValue::from_raw(baseline.0).unwrap().setting()
            );
            let affinity =
                crate::platform::windows::cpu_allocation::validate_group_zero_affinity(&readback)
                    .and_then(|()| {
                        crate::platform::windows::cpu_allocation::query_affinity(&readback)
                    })
                    .map(|(mask, _)| mask);
            assert_eq!(
                crate::control::cpu_allocation::current_process_affinity(&target, true).ok(),
                affinity.ok()
            );
            target.creation_time ^= 1;
            assert!(matches!(
                current_process_priority(&target, true),
                Err(ProcessControlError::ProcessExited)
            ));

            target.creation_time = observed.creation_time.unwrap();
            verify(observed, &target, baseline, &read_state);
        },
    );
}

fn verify_live_adaptive_restraint_power(
    controller: &mut PriorityEfficiencyController,
    target: &ProcessActionTarget,
) -> Result<(), String> {
    let control_target = ProcessControlTarget::from_action_target(target);
    let (_, process) = controller
        .platform
        .open(&control_target, true)
        .map_err(|error| error.to_string())?;
    let original = controller
        .platform
        .query_power(&process)
        .map_err(|error| error.to_string())?;
    let speed = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    let baseline = PowerThrottlingState {
        control_mask: original.control_mask & !speed,
        state_mask: original.state_mask & !speed,
        ..original
    };
    if baseline != original {
        controller
            .platform
            .apply_power(&process, baseline)
            .map_err(|error| error.to_string())?;
    }

    let priority_claim = PriorityClassClaim {
        target: control_target.clone(),
        owner: ControlOwner::AdaptiveEngine,
        priority: PriorityClassValue::BelowNormal,
        preservation: PriorityClassPreservation::OnlyNormal,
    };
    let outcome = controller
        .apply_priority_claim(priority_claim, true)
        .map_err(|error| error.to_string())?;
    assert_eq!(outcome, ProcessPropertyApplyOutcome::Applied);
    let outcome = controller
        .apply_adaptive_restraint_power(control_target, true)
        .map_err(|error| error.to_string())?;
    assert_eq!(outcome, ProcessPropertyApplyOutcome::Applied);
    assert_eq!(
        controller
            .platform
            .query_power(&process)
            .map_err(|error| error.to_string())?,
        baseline.with_execution_speed_enabled()
    );
    let release = controller.release_adaptive_restraint_power_except(&BTreeSet::new());
    assert!(release.failures.is_empty(), "{release:?}");
    assert_eq!(release.restored_processes, 1);
    assert_eq!(
        controller
            .platform
            .query_power(&process)
            .map_err(|error| error.to_string())?,
        baseline
    );
    assert_eq!(
        controller
            .platform
            .query_priority(&process)
            .map_err(|error| error.to_string())?,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    controller.shutdown()?;
    if baseline != original {
        controller
            .platform
            .apply_power(&process, original)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
#[test]
fn helper_exit_retry_only_releases_verified_priority_when_due_and_leaves_power_pending() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    let expected_power = controller.platform.processes[&7].power;
    controller.platform.fail_next_priority_begin = true;
    controller.platform.fail_next_power_begin = true;
    let failed = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert_eq!(failed.failures.len(), 2);
    assert!(controller.has_pending_priority_release());

    controller.platform.events.clear();
    controller.platform.recovery_helper_exited = true;
    controller.platform.fail_next_priority_begin = true;
    let due = controller.release_retry_at.unwrap();
    assert!(controller
        .retry_priority_after_helper_exit(due - Duration::from_millis(1))
        .efficiency_mode
        .is_none());
    assert!(controller.platform.events.is_empty());

    let retries = controller.retry_priority_after_helper_exit(due);
    assert_eq!(retries.efficiency_mode.unwrap().restored_processes, 0);
    assert_eq!(
        controller.platform.events,
        [FakeEvent::Priority(7, NORMAL_PRIORITY_CLASS)]
    );
    assert_eq!(controller.platform.processes[&7].power, expected_power);
    assert!(!controller.has_pending_priority_release());
    assert_eq!(controller.efficiency_mode_release_failures().count(), 1);
}

#[test]
fn helper_exit_retry_skips_unverified_priority_and_replacement_claims() {
    for replacement in [false, true] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        if replacement {
            controller
                .apply_priority_claim(restraint_claim(7, 1), true)
                .unwrap();
        }
        controller
            .apply_priority_claim(
                priority_claim(
                    7,
                    1,
                    ControlOwner::ProcessPriority,
                    PriorityClassValue::AboveNormal,
                ),
                true,
            )
            .unwrap();
        controller.platform.fail_next_priority_begin = true;
        let release = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
        assert_eq!(release.failures.len(), 1);
        if !replacement {
            controller
                .managed_priorities
                .get_mut(&identity(7, 1))
                .unwrap()
                .ownership = PropertyOwnership::Unconfirmed;
        }
        controller.platform.events.clear();
        controller.platform.recovery_helper_exited = true;
        let due = controller.release_retry_at.unwrap();
        let retries = controller.retry_priority_after_helper_exit(due);
        assert_eq!(retries.process_priority_restored, None);
        assert!(controller.platform.events.is_empty());
        assert!(!controller.has_pending_priority_release());
        assert_eq!(controller.process_priority_release_failures().count(), 1);
        assert_eq!(
            controller.release_retry_delay(due),
            Some(Duration::from_secs(1))
        );
    }
}

#[test]
fn failed_forget_after_external_priority_change_never_reauthorizes_a_write() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::AboveNormal,
            ),
            true,
        )
        .unwrap();
    controller.platform.events.clear();
    controller.platform.processes.get_mut(&7).unwrap().priority = BELOW_NORMAL_PRIORITY_CLASS;
    controller.platform.fail_priority_relinquish = true;
    let release = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert_eq!(release.failures.len(), 1);
    assert!(!controller.has_pending_priority_release());

    controller.platform.processes.get_mut(&7).unwrap().priority = ABOVE_NORMAL_PRIORITY_CLASS;
    controller.platform.recovery_helper_exited = true;
    controller.platform.fail_next_priority_begin = true;
    let due = controller.release_retry_at.unwrap();
    let retries = controller.retry_priority_after_helper_exit(due);
    assert_eq!(retries.process_priority_restored, None);
    controller.shutdown().unwrap();
    assert!(controller.platform.events.is_empty());
    assert_eq!(
        controller.platform.processes[&7].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
}

#[test]
fn exited_priority_target_retires_after_confirmed_helper_exit_even_if_forget_fails() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(
            priority_claim(
                7,
                1,
                ControlOwner::ProcessPriority,
                PriorityClassValue::AboveNormal,
            ),
            true,
        )
        .unwrap();
    controller.platform.events.clear();
    controller.platform.processes.get_mut(&7).unwrap().identity = identity(7, 2);
    controller.platform.fail_priority_relinquish = true;
    let release = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert_eq!(release.failures.len(), 1);
    assert!(controller.has_pending_priority_release());

    controller.platform.recovery_helper_exited = true;
    let due = controller.release_retry_at.unwrap();
    let retries = controller.retry_priority_after_helper_exit(due);
    assert_eq!(retries.process_priority_restored, Some(0));
    assert!(controller.platform.events.is_empty());
    assert!(!controller.has_pending_priority_release());
    assert!(!controller.has_managed_state());
    assert_eq!(controller.release_retry_delay(due), None);
}

#[test]
fn uncertain_identity_on_release_or_journal_recheck_preserves_both_baselines() {
    for journal_failed in [false, true] {
        let mut controller =
            PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
        controller
            .apply_efficiency_claim(efficiency_claim(7, 1), true)
            .unwrap();
        controller.platform.events.clear();
        controller.platform.unavailable_identity = if journal_failed {
            // Each initial open succeeds. Only the exit recheck after a failed begin is uncertain.
            controller.platform.fail_next_priority_begin = true;
            controller.platform.fail_next_power_begin = true;
            VecDeque::from([false, true, false, true])
        } else {
            VecDeque::from([true, true])
        };
        let failed = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
        assert_eq!(failed.restored_processes, 0);
        assert_eq!(failed.failures.len(), 2);
        assert!(controller.platform.unavailable_identity.is_empty());
        assert!(controller.platform.events.is_empty());
        for failure in &failed.failures {
            if journal_failed {
                assert!(matches!(
                    &failure.error,
                    ProcessControlError::Recovery(message) if message.contains("begin failure")
                ));
            } else {
                assert!(matches!(
                    failure.error,
                    ProcessControlError::IdentityUnavailable(_)
                ));
            }
        }
        let due = controller.release_retry_at.unwrap();
        let restored = controller
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert!(restored.failures.is_empty());
        assert_eq!(restored.restored_processes, 1);
        assert!(!controller.has_managed_state());
        assert_eq!(
            controller.platform.processes[&7].priority,
            NORMAL_PRIORITY_CLASS
        );
        assert_eq!(controller.platform.processes[&7].power, baseline_power());
    }
}

#[test]
fn failed_policy_releases_retry_without_claims_or_another_policy_update() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    controller.platform.fail_next_priority_apply = true;
    controller.platform.fail_next_power_apply = true;
    let failed = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert_eq!(failed.failures.len(), 2);
    assert!(controller.priority_claims.is_empty());
    assert!(controller.power_claims.is_empty());
    let early = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert_eq!(early.restored_processes, 0);
    assert!(early.failures.is_empty());
    let due = controller.release_retry_at.unwrap();
    assert!(controller
        .retry_pending_releases(due - Duration::from_millis(1))
        .efficiency_mode
        .is_none());
    // A second transient failure must preserve the queue and its bounded retry deadline.
    controller.platform.fail_next_priority_apply = true;
    let partial = controller
        .retry_pending_releases(due)
        .efficiency_mode
        .unwrap();
    assert_eq!(partial.restored_processes, 0);
    assert!(partial.failures.is_empty());
    assert_eq!(controller.efficiency_mode_release_failures().count(), 1);
    assert_eq!(
        controller.release_retry_delay(due),
        Some(Duration::from_secs(1))
    );

    for (seconds, newly_reported) in [(1, true), (2, false)] {
        controller.platform.fail_next_priority_begin = true;
        let retries = controller.retry_pending_releases(due + Duration::from_secs(seconds));
        let background = retries.efficiency_mode.unwrap();
        assert_eq!(background.failures.len(), usize::from(newly_reported));
        let pending = controller
            .efficiency_mode_release_failures()
            .next()
            .unwrap();
        assert!(pending
            .error
            .to_string()
            .contains("injected priority begin failure"));
    }

    let restored = controller
        .retry_pending_releases(due + Duration::from_secs(3))
        .efficiency_mode
        .unwrap();
    assert!(restored.failures.is_empty());
    assert_eq!(restored.restored_processes, 1);
    assert_eq!(controller.efficiency_mode_release_failures().count(), 0);
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert!(!controller.has_managed_state());
    assert_eq!(controller.release_retry_delay(due), None);
}

#[test]
fn verified_baseline_is_not_reported_restored_while_journal_release_is_unconfirmed() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_efficiency_claim(efficiency_claim(7, 1), true)
        .unwrap();
    controller.platform.fail_next_power_commit = true;
    controller.platform.fail_power_relinquish = true;

    let released = controller.release_all_efficiency_policy(ControlOwner::EfficiencyMode);
    assert_eq!(controller.platform.processes[&7].power, baseline_power());
    assert_eq!(released.restored_processes, 0);
    assert_eq!(controller.efficiency_mode_release_failures().count(), 1);
    assert!(controller.has_managed_state());

    controller.platform.fail_power_relinquish = false;
    let due = controller.release_retry_at.unwrap();
    let report = controller
        .retry_pending_releases(due)
        .efficiency_mode
        .unwrap();
    assert_eq!(report.restored_processes, 0);
    assert!(report.failures.is_empty());
    assert_eq!(controller.efficiency_mode_release_failures().count(), 0);
    assert!(!controller.has_managed_state());
}

#[test]
fn pending_release_reconciles_the_current_claim_instead_of_restoring_over_it() {
    let mut controller =
        PriorityEfficiencyController::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
    controller
        .apply_priority_claim(restraint_claim(7, 1), true)
        .unwrap();
    let stored = priority_claim(
        7,
        1,
        ControlOwner::ProcessPriority,
        PriorityClassValue::AboveNormal,
    );
    controller
        .apply_priority_claim(stored.clone(), true)
        .unwrap();
    controller.platform.fail_next_priority_apply = true;
    assert_eq!(
        controller
            .release_all_priority_policy(ControlOwner::ProcessPriority)
            .failures
            .len(),
        1
    );
    let due = controller.release_retry_at.unwrap();
    let retries = controller.retry_pending_releases(due);
    assert!(retries.other.failures.is_empty());
    assert!(retries.efficiency_mode.is_none());
    assert_eq!(retries.process_priority_restored, Some(0));
    assert_eq!(
        controller.platform.processes[&7].priority,
        BELOW_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.release_retry_delay(due), None);
    controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
    controller.apply_priority_claim(stored, true).unwrap();
    controller.platform.fail_next_priority_apply = true;
    let failed = controller.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert_eq!(failed.failures.len(), 1);
    assert_eq!(controller.process_priority_release_failures().count(), 1);

    let due = controller.release_retry_at.unwrap();
    let retries = controller.retry_pending_releases(due);
    assert_eq!(retries.process_priority_restored, Some(1));
    assert!(retries.other.failures.is_empty());
    assert_eq!(controller.process_priority_release_failures().count(), 0);
    assert_eq!(
        controller.platform.processes[&7].priority,
        NORMAL_PRIORITY_CLASS
    );
}
