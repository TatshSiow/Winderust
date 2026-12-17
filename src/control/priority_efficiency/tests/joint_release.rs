use super::*;
use ControlOwner::{EfficiencyMode, ProcessPriority};
use FakeEvent::{Power, Priority};
use PriorityClassValue::{AboveNormal, BelowNormal};

type Controller = PriorityEfficiencyController<FakePlatform>;

// A withdraws both claims. B leaves Efficiency Mode for a current priority.
fn each_pair(
    previous_priority: bool,
    mut check: impl FnMut(&mut Controller, &ProcessIdentity, &ProcessIdentity),
) {
    for (a, b) in [(7, 8), (8, 7)] {
        for siblings in [false, true] {
            let a = identity(a, 1);
            let b = if siblings {
                ProcessIdentity::new(b, a.name.clone(), a.executable_path.clone(), 2, Some(1))
            } else {
                identity(b, 2)
            };
            let mut controller = Controller::with_platform(FakePlatform::default());
            for process in [&a, &b] {
                controller.platform.processes.insert(
                    process.id,
                    FakeProcess {
                        identity: process.clone(),
                        priority: NORMAL_PRIORITY_CLASS,
                        power: baseline_power(),
                    },
                );
                controller
                    .apply_efficiency_claim(
                        EfficiencyModeClaim {
                            target: process.target(),
                            owner: EfficiencyMode,
                            ignore_timer_resolution: false,
                        },
                        false,
                    )
                    .unwrap();
                if process == &a || previous_priority {
                    assert_eq!(
                        controller.apply_priority_claim(claim(process, BelowNormal), false),
                        Ok(ProcessPropertyApplyOutcome::Shadowed)
                    );
                }
            }
            controller.platform.events.clear();
            check(&mut controller, &a, &b);
        }
    }
}

fn claim(process: &ProcessIdentity, priority: PriorityClassValue) -> PriorityClassClaim {
    PriorityClassClaim {
        target: process.target(),
        owner: ProcessPriority,
        priority,
        preservation: PriorityClassPreservation::Exact,
    }
}

fn release(
    controller: &mut Controller,
    b: &ProcessIdentity,
) -> (PriorityEfficiencyReleaseSummary, ProcessPriorityResults) {
    let active = BTreeSet::from([b.key()]);
    let allow_replacement = !controller.platform.recovery_blocked;
    let mut results = ProcessPriorityResults::default();
    let summary = controller.release_efficiency_policy_except_with_process_priority(
        &BTreeSet::new(),
        &active,
        |key, previous| {
            assert_eq!(key, &b.key());
            assert_eq!(previous.priority, BelowNormal);
            allow_replacement.then(|| PriorityReplacement::Immediate(claim(b, AboveNormal)))
        },
        &mut results,
        false,
    );
    let later = controller.release_priority_policy_except(ProcessPriority, &active);
    assert!(later.failures.is_empty());
    assert_eq!(later.restored_processes, 0);
    (summary, results)
}

fn assert_only_b(controller: &Controller, a: &ProcessIdentity, b: &ProcessIdentity) {
    assert!(controller.effective_priority_claim(&a.key()).is_none());
    assert_eq!(
        controller.platform.processes[&a.id].priority,
        NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        controller.platform.processes[&b.id].priority,
        ABOVE_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(controller.managed_priorities.len(), 1);
    let managed = &controller.managed_priorities[b];
    assert_eq!(managed.owner, ProcessPriority);
    assert_eq!(managed.baseline, NORMAL_PRIORITY_CLASS);
    assert_eq!(managed.expected, ABOVE_NORMAL_PRIORITY_CLASS);
    assert!(managed.ownership == PropertyOwnership::Verified);
    assert_eq!(
        controller
            .effective_priority_claim(&b.key())
            .unwrap()
            .priority,
        AboveNormal
    );
    assert!(controller.managed_power.is_empty());
    assert!(controller.power_claims.is_empty());
    assert_eq!(controller.release_retry_delay(Instant::now()), None);
}

fn writes(id: u32, priority: u32) -> [FakeEvent; 2] {
    [Priority(id, priority), Power(id, baseline_power())]
}

#[test]
fn dual_withdrawal_keeps_the_other_process_handoff_current() {
    each_pair(true, |controller, a, b| {
        let (summary, results) = release(controller, b);
        assert!(summary.failures.is_empty());
        assert_eq!(summary.restored_processes, 2);
        let withdrawn = writes(a.id, NORMAL_PRIORITY_CLASS);
        let handoff = writes(b.id, ABOVE_NORMAL_PRIORITY_CLASS);
        let ordered = if a.id < b.id {
            [withdrawn, handoff]
        } else {
            [handoff, withdrawn]
        };
        assert_eq!(controller.platform.events, ordered.concat());
        assert_eq!(
            results.completed[&b.key()],
            Ok(ProcessPropertyApplyOutcome::Applied)
        );
        assert_only_b(controller, a, b);
    });
}

#[test]
fn failed_dual_withdrawal_retries_only_the_withdrawn_process() {
    each_pair(true, |controller, a, b| {
        controller.platform.deny_open_for = Some(a.id);
        let (summary, results) = release(controller, b);
        assert_eq!(summary.failures.len(), 2);
        assert_eq!(controller.efficiency_mode_release_failures().count(), 2);
        assert_eq!(controller.process_priority_release_failures().count(), 0);
        assert_eq!(
            controller.platform.events,
            writes(b.id, ABOVE_NORMAL_PRIORITY_CLASS)
        );
        assert_eq!(
            results.completed[&b.key()],
            Ok(ProcessPropertyApplyOutcome::Applied)
        );
        assert_eq!(controller.managed_priorities[a].owner, EfficiencyMode);
        assert_eq!(controller.managed_priorities[b].owner, ProcessPriority);
        assert!(controller.effective_priority_claim(&a.key()).is_none());
        controller.platform.deny_open_for = None;
        controller.platform.events.clear();
        let due = controller.release_retry_at.unwrap();
        controller.retry_pending_releases(due - Duration::from_millis(1));
        assert!(controller.platform.events.is_empty());
        controller.retry_pending_releases(due);
        assert_eq!(
            controller.platform.events,
            writes(a.id, NORMAL_PRIORITY_CLASS)
        );
        assert_only_b(controller, a, b);
    });
}

#[test]
fn blocked_recovery_allows_only_the_unclaimed_priority_after_confirmed_helper_exit() {
    each_pair(true, |controller, a, b| {
        controller.platform.recovery_blocked = true;
        let (summary, results) = release(controller, b);
        assert!(results.is_empty());
        assert_eq!(summary.failures.len(), 4);
        assert!(summary
            .failures
            .iter()
            .all(|failure| failure.error.is_mutation_recovery_blocked()));
        assert!(controller.platform.events.is_empty());
        assert!(controller.effective_priority_claim(&a.key()).is_none());
        assert_eq!(
            controller
                .effective_priority_claim(&b.key())
                .unwrap()
                .priority,
            BelowNormal
        );
        controller.platform.recovery_helper_exited = true;
        controller.retry_priority_after_helper_exit(controller.release_retry_at.unwrap());
        assert_eq!(
            controller.platform.events,
            [Priority(a.id, NORMAL_PRIORITY_CLASS)]
        );
        assert!(!controller.managed_priorities.contains_key(a));
        assert_eq!(controller.managed_priorities[b].owner, EfficiencyMode);
        assert_eq!(
            controller.platform.processes[&b.id].priority,
            IDLE_PRIORITY_CLASS
        );
        assert_eq!(controller.managed_power.len(), 2);
        assert_eq!(controller.efficiency_mode_release_failures().count(), 3);
    });
}

#[test]
fn first_priority_claim_waits_for_ordinary_application_after_baseline_restoration() {
    each_pair(false, |controller, a, b| {
        let (summary, results) = release(controller, b);
        assert!(summary.failures.is_empty());
        assert!(results.is_empty());
        assert_eq!(
            controller.platform.events,
            [
                writes(7, NORMAL_PRIORITY_CLASS),
                writes(8, NORMAL_PRIORITY_CLASS)
            ]
            .concat()
        );
        assert!(!controller.has_managed_state());
        controller.platform.events.clear();
        controller
            .apply_priority_claim(claim(b, AboveNormal), false)
            .unwrap();
        assert_eq!(
            controller.platform.events,
            [Priority(b.id, ABOVE_NORMAL_PRIORITY_CLASS)]
        );
        assert_only_b(controller, a, b);
    });
}
