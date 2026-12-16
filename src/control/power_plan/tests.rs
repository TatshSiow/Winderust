mod restraint_core_parking;

use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
    rc::Rc,
};

use super::*;
use crate::{
    config::{
        ByCpuLoadRule, ByCpuLoadSettings, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison,
    },
    features::power_plan_control::{ByCpuLoadDecision, ByCpuLoadScheduler},
};

fn switch_active_verified<P: PowerPlanPlatform>(
    platform: &mut P,
    target_guid: &str,
) -> Result<SwitchTransition, String> {
    let previous_guid = platform.active_guid()?;
    let recovery = begin_switch_if_needed(platform, &previous_guid, target_guid)?;
    switch_from_verified(platform, previous_guid, target_guid, recovery)
        .map_err(|failure| failure.message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailurePoint {
    Begin,
    Apply,
    Verify,
    Commit,
    Forget,
    Delete,
}

struct FakeRecoveryIntent {
    events: Rc<RefCell<Vec<String>>>,
    journal: Rc<RefCell<Vec<(String, String)>>>,
    pending: Rc<RefCell<Vec<(String, String)>>>,
    resolution_failure: Rc<RefCell<bool>>,
    transition: (String, String),
    fail_commit: bool,
    completed: bool,
}

struct FakeDeferredIntent {
    events: Rc<RefCell<Vec<String>>>,
    journal: Rc<RefCell<Vec<(String, String)>>>,
    pending: Rc<RefCell<Vec<(String, String)>>>,
    resolution_failure: Rc<RefCell<bool>>,
    transition: (String, String),
}

impl PowerPlanDeferredRecoveryIntent for FakeDeferredIntent {
    fn resolve(&mut self, applied: bool) -> Result<(), String> {
        self.events.borrow_mut().push(format!("resolve:{applied}"));
        if *self.resolution_failure.borrow() {
            return Err("injected pending resolution failure".to_owned());
        }
        self.pending
            .borrow_mut()
            .retain(|transition| transition != &self.transition);
        if applied {
            self.journal.borrow_mut().push(self.transition.clone());
        }
        Ok(())
    }
}

impl PowerPlanRecoveryIntent for FakeRecoveryIntent {
    type Deferred = FakeDeferredIntent;

    fn commit(mut self) -> Result<(), (String, Self::Deferred)> {
        self.events.borrow_mut().push("commit".to_owned());
        if self.fail_commit {
            Err(("injected commit failure".to_owned(), self.defer()))
        } else {
            self.completed = true;
            self.pending
                .borrow_mut()
                .retain(|transition| transition != &self.transition);
            self.journal.borrow_mut().push(self.transition.clone());
            Ok(())
        }
    }

    fn defer(mut self) -> Self::Deferred {
        self.completed = true;
        self.events.borrow_mut().push("defer".to_owned());
        FakeDeferredIntent {
            events: Rc::clone(&self.events),
            journal: Rc::clone(&self.journal),
            pending: Rc::clone(&self.pending),
            resolution_failure: Rc::clone(&self.resolution_failure),
            transition: self.transition.clone(),
        }
    }
}

impl Drop for FakeRecoveryIntent {
    fn drop(&mut self) {
        if !self.completed {
            self.events.borrow_mut().push("cancel".to_owned());
            self.pending
                .borrow_mut()
                .retain(|transition| transition != &self.transition);
        }
    }
}

struct FakePlatform {
    active: String,
    change_on_begin: Option<String>,
    query_changes: VecDeque<Option<String>>,
    query_count: usize,
    query_failures: BTreeSet<usize>,
    apply_results: VecDeque<(bool, Result<(), String>)>,
    plans: BTreeSet<String>,
    events: Rc<RefCell<Vec<String>>>,
    journal: Rc<RefCell<Vec<(String, String)>>>,
    pending: Rc<RefCell<Vec<(String, String)>>>,
    resolution_failure: Rc<RefCell<bool>>,
    helper_exited: bool,
    failure: Option<FailurePoint>,
    verify_wrong_guid: bool,
    next_adaptive: u32,
    processor_values: Option<ProcessorPowerSourceValues>,
    previous_processor_values: Option<ProcessorPowerSourceValues>,
    fail_partial_processor_write: bool,
    class1_core_parking_values: Class1CoreParkingValues,
    fail_class1_core_parking_read: bool,
    fail_partial_class1_core_parking_write: bool,
    fail_duplicate: bool,
    initialization_failure: Option<&'static str>,
}

impl FakePlatform {
    fn new(active: &str) -> Self {
        Self {
            active: active.to_owned(),
            change_on_begin: None,
            query_changes: VecDeque::new(),
            query_count: 0,
            query_failures: BTreeSet::new(),
            apply_results: VecDeque::new(),
            plans: BTreeSet::from([active.to_owned()]),
            events: Rc::new(RefCell::new(Vec::new())),
            journal: Rc::new(RefCell::new(Vec::new())),
            pending: Rc::new(RefCell::new(Vec::new())),
            resolution_failure: Rc::new(RefCell::new(false)),
            helper_exited: false,
            failure: None,
            verify_wrong_guid: false,
            next_adaptive: 1,
            processor_values: None,
            previous_processor_values: None,
            fail_partial_processor_write: false,
            class1_core_parking_values: Class1CoreParkingValues {
                ac: 30,
                battery: 20,
            },
            fail_class1_core_parking_read: false,
            fail_partial_class1_core_parking_write: false,
            fail_duplicate: false,
            initialization_failure: None,
        }
    }
}

impl PowerPlanPlatform for FakePlatform {
    type RecoveryIntent = FakeRecoveryIntent;

    fn active_guid(&mut self) -> Result<String, String> {
        self.events.borrow_mut().push("query".to_owned());
        self.query_count += 1;
        if let Some(Some(guid)) = self.query_changes.pop_front() {
            self.active = guid;
        }
        if self.query_failures.contains(&self.query_count) {
            return Err("injected active query failure".to_owned());
        }
        if self.failure == Some(FailurePoint::Verify) && self.verify_wrong_guid {
            self.verify_wrong_guid = false;
            self.active = "external".to_owned();
        }
        Ok(self.active.clone())
    }

    fn begin_switch(
        &mut self,
        original_guid: &str,
        expected_guid: &str,
    ) -> Result<Self::RecoveryIntent, String> {
        self.events
            .borrow_mut()
            .push(format!("begin:{original_guid}->{expected_guid}"));
        if self.helper_exited || self.failure == Some(FailurePoint::Begin) {
            return Err("injected begin failure".to_owned());
        }
        if let Some(guid) = self.change_on_begin.take() {
            self.active = guid;
        }
        self.pending
            .borrow_mut()
            .push((original_guid.to_owned(), expected_guid.to_owned()));
        Ok(FakeRecoveryIntent {
            events: Rc::clone(&self.events),
            journal: Rc::clone(&self.journal),
            pending: Rc::clone(&self.pending),
            resolution_failure: Rc::clone(&self.resolution_failure),
            transition: (original_guid.to_owned(), expected_guid.to_owned()),
            fail_commit: self.failure == Some(FailurePoint::Commit),
            completed: false,
        })
    }

    fn set_active(&mut self, guid: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("apply:{guid}"));
        if let Some((apply, result)) = self.apply_results.pop_front() {
            if apply {
                self.active = guid.to_owned();
            }
            return result;
        }
        if self.failure == Some(FailurePoint::Apply) {
            self.failure = None;
            return Err("injected apply failure".to_owned());
        }
        self.active = guid.to_owned();
        if self.failure == Some(FailurePoint::Verify) {
            self.verify_wrong_guid = true;
        }
        Ok(())
    }

    fn forget_switches(&mut self) -> Result<(), String> {
        self.events.borrow_mut().push("forget".to_owned());
        if self.helper_exited || self.failure == Some(FailurePoint::Forget) {
            return Err("injected forget failure".to_owned());
        }
        self.journal.borrow_mut().clear();
        self.pending.borrow_mut().clear();
        Ok(())
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        self.helper_exited
    }

    fn duplicate_adaptive_plan(&mut self, _source_guid: &str) -> Result<String, String> {
        if self.fail_duplicate {
            return Err("injected duplication failure".to_owned());
        }
        let guid = format!("adaptive-{}", self.next_adaptive);
        self.next_adaptive += 1;
        self.plans.insert(guid.clone());
        self.events.borrow_mut().push(format!("duplicate:{guid}"));
        Ok(guid)
    }

    fn initialize_adaptive_plan(&mut self, guid: &str, _source_guid: &str) -> Result<(), String> {
        assert!(self.plans.contains(guid));
        self.events.borrow_mut().push(format!("initialize:{guid}"));
        if let Some(stage) = self.initialization_failure {
            Err(format!("injected {stage} failure"))
        } else {
            Ok(())
        }
    }

    fn delete_plan(&mut self, guid: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("delete:{guid}"));
        if self.failure == Some(FailurePoint::Delete) {
            return Err("injected delete failure".to_owned());
        }
        self.plans.remove(guid);
        Ok(())
    }

    fn apply_processor_values(
        &mut self,
        guid: &str,
        values: ProcessorPowerSourceValues,
        previous: Option<ProcessorPowerSourceValues>,
    ) -> Result<(), String> {
        self.events.borrow_mut().push(format!("configure:{guid}"));
        self.previous_processor_values = previous;
        if std::mem::take(&mut self.fail_partial_processor_write) {
            self.processor_values.get_or_insert(values).ac = values.ac;
            return Err("injected partial processor write".into());
        }
        self.processor_values = Some(values);
        Ok(())
    }

    fn read_class1_core_parking(&mut self, guid: &str) -> Result<Class1CoreParkingValues, String> {
        assert!(guid.starts_with("adaptive-") && self.plans.contains(guid));
        self.events
            .borrow_mut()
            .push(format!("read-class1-parking:{guid}"));
        if self.fail_class1_core_parking_read {
            return Err("injected class 1 battery baseline read failure".to_owned());
        }
        Ok(self.class1_core_parking_values)
    }

    fn apply_class1_core_parking(
        &mut self,
        guid: &str,
        values: Class1CoreParkingValues,
        _previous: Option<Class1CoreParkingValues>,
    ) -> Result<(), String> {
        assert!(guid.starts_with("adaptive-") && self.plans.contains(guid));
        self.events.borrow_mut().push(format!(
            "configure-class1-parking:{guid}:{}:{}",
            values.ac, values.battery
        ));
        if std::mem::take(&mut self.fail_partial_class1_core_parking_write) {
            self.class1_core_parking_values.ac = values.ac;
            return Err("injected partial class 1 parking write".to_owned());
        }
        self.class1_core_parking_values = values;
        Ok(())
    }
}

#[test]
fn incomplete_initialization_retains_the_duplicate_until_cleanup_succeeds() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.initialization_failure = Some("initialization");
    controller.platform.failure = Some(FailurePoint::Delete);
    let error = controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap_err();
    assert!(error.contains("initialization"));
    assert!(error.contains("delete"));
    assert_eq!(
        controller.adaptive_plan.as_ref().unwrap().plan_guid,
        "adaptive-1"
    );
    assert!(!controller.adaptive_active());
    assert_eq!(controller.platform.active, "original");
    assert!(controller.platform.processor_values.is_none());
    assert!(controller.switch_manual("ADAPTIVE-1", now).is_err());
    assert!(!controller.switch_manual("original", now).unwrap());
    controller.platform.active = "ADAPTIVE-1".to_owned();
    assert!(controller.switch_manual("manual", now).is_err());
    assert_eq!(
        controller.status().owner,
        Some(PowerPlanOwner::AdaptiveProcessorPower)
    );
    controller.platform.active = "original".to_owned();
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| { event.starts_with("configure:") || event.starts_with("apply:") }));
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .is_err());
    assert_eq!(controller.platform.next_adaptive, 2);
    let events_before_retry = controller.platform.events.borrow().len();
    controller
        .retry_pending_cleanup(now + Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        controller.platform.events.borrow().len(),
        events_before_retry
    );
    assert!(controller
        .retry_pending_cleanup(now + SWITCH_RETRY_INTERVAL)
        .is_err());
    assert_eq!(controller.platform.next_adaptive, 2);
    controller.platform.failure = None;
    controller
        .retry_pending_cleanup(now + SWITCH_RETRY_INTERVAL * 2)
        .unwrap();
    assert!(controller.adaptive_plan.is_none());
    assert!(controller.cleanup_retry_delay(now).is_none());
    assert!(!controller.platform.plans.contains("adaptive-1"));
    assert_eq!(controller.platform.next_adaptive, 2);
    controller.platform.initialization_failure = None;
    controller
        .reconcile_adaptive(adaptive_request(), now + SWITCH_RETRY_INTERVAL * 3)
        .unwrap();
    assert_eq!(controller.platform.active, "adaptive-2");
    controller
        .shutdown(now + SWITCH_RETRY_INTERVAL * 4)
        .unwrap();
}

#[test]
fn failed_duplication_never_initializes_or_claims_a_plan() {
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.fail_duplicate = true;
    assert!(controller
        .reconcile_adaptive(adaptive_request(), Instant::now())
        .is_err());
    assert!(controller.adaptive_plan.is_none());
    assert!(controller.cleanup_retry_delay(Instant::now()).is_none());
    assert_eq!(
        controller.platform.plans,
        BTreeSet::from(["original".to_owned()])
    );
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("initialize:") || event.starts_with("delete:")));
}

#[test]
fn incomplete_initialization_preserves_ordinary_restoration_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.initialization_failure = Some("name");
    controller.platform.failure = Some(FailurePoint::Delete);
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .is_err());
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert_eq!(
        controller.ordinary_expected_guid.as_deref(),
        Some("ordinary")
    );
    assert_eq!(controller.platform.active, "ordinary");
    controller.platform.failure = None;
    controller.shutdown(now + Duration::from_secs(2)).unwrap();
    assert_eq!(controller.platform.active, "original");
    assert!(!controller.platform.plans.contains("adaptive-1"));
}

#[test]
fn external_change_during_incomplete_initialization_is_not_overwritten() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.initialization_failure = Some("description");
    controller.platform.failure = Some(FailurePoint::Delete);
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .is_err());
    controller.platform.active = "external".to_owned();
    controller.platform.failure = None;
    controller
        .retry_pending_cleanup(now + SWITCH_RETRY_INTERVAL * 2)
        .unwrap();
    controller
        .shutdown(now + SWITCH_RETRY_INTERVAL * 3)
        .unwrap();
    assert_eq!(controller.platform.active, "external");
    assert!(!controller.platform.plans.contains("adaptive-1"));
}

#[test]
fn successful_initialization_precedes_processor_configuration_and_activation() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    let events = controller.platform.events.borrow();
    let duplicate = events
        .iter()
        .position(|event| event == "duplicate:adaptive-1")
        .unwrap();
    let initialize = events
        .iter()
        .position(|event| event == "initialize:adaptive-1")
        .unwrap();
    let configure = events
        .iter()
        .position(|event| event == "configure:adaptive-1")
        .unwrap();
    let activate = events
        .iter()
        .position(|event| event == "apply:adaptive-1")
        .unwrap();
    assert!(duplicate < initialize && initialize < configure && configure < activate);
    drop(events);
    controller.shutdown(now + Duration::from_secs(1)).unwrap();
}

#[test]
fn failed_setup_keeps_the_guid_until_cleanup_succeeds() {
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.failure = Some(FailurePoint::Delete);
    controller.platform.fail_partial_processor_write = true;
    let now = Instant::now();
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now)
        .is_err());
    assert_eq!(
        controller.adaptive_plan.as_ref().unwrap().plan_guid,
        "adaptive-1"
    );
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .is_err());
    assert_eq!(controller.platform.next_adaptive, 2);
    assert!(controller
        .retry_pending_cleanup(now + Duration::from_secs(16))
        .is_err());
    assert_eq!(controller.platform.next_adaptive, 2);
    controller.platform.failure = None;
    controller
        .retry_pending_cleanup(now + Duration::from_secs(32))
        .unwrap();
    assert!(controller.adaptive_plan.is_none());
    assert!(!controller.platform.plans.contains("adaptive-1"));
    assert_eq!(controller.platform.active, "original");
}

fn decision(target: Option<&str>) -> DecisionOutcome {
    DecisionOutcome {
        rule_index: None,
        power_plan_guid: target.map(str::to_owned),
        state: DecisionState::NoPowerPlanSelected,
        reason: "test decision".to_owned(),
        focus_process_id: None,
        restore_previous_plan: false,
        observation_hold: ObservationHold::None,
        cpu_load_match: None,
        competing_modes: Vec::new(),
    }
}

fn restoration_observation() -> DecisionOutcome {
    let mut decision = decision(None);
    decision.restore_previous_plan = true;
    decision
}

fn focus_decision(target: &str, process_id: u32) -> DecisionOutcome {
    let mut decision = decision(Some(target));
    decision.state = DecisionState::ByFocus;
    decision.focus_process_id = Some(process_id);
    decision.restore_previous_plan = true;
    decision
}

fn competing_focus_decision(target: &str) -> DecisionOutcome {
    let mut decision = focus_decision(target, 10);
    decision.competing_modes.push(QualifiedPowerPlan {
        state: DecisionState::ByTime,
        rule_index: Some(0),
        target_guid: "schedule".into(),
        cpu_load_match: None,
    });
    decision
}

fn focus_observation(hold: ObservationHold, process_id: Option<u32>) -> DecisionOutcome {
    let mut decision = restoration_observation();
    decision.observation_hold = hold;
    decision.focus_process_id = process_id;
    decision
}

fn temporary_decision(target: &str, state: DecisionState) -> DecisionOutcome {
    let mut decision = decision(Some(target));
    decision.state = state;
    decision.restore_previous_plan = true;
    decision
}

#[test]
fn every_temporary_handoff_keeps_one_baseline_and_restores_only_after_yield() {
    use DecisionState::{
        ByActivityActive, ByActivityIdle, ByCpuLoad, ByFocus, ByRunningApp, ByTime,
    };
    let sources = [
        ByFocus,
        ByRunningApp,
        ByCpuLoad,
        ByActivityIdle,
        ByActivityActive,
        ByTime,
    ];
    let now = Instant::now();
    for first in sources {
        for next in sources {
            for target in ["first", "second"] {
                let mut controller =
                    PowerPlanController::with_platform(FakePlatform::new("original"));
                let mut acquire = temporary_decision("first", first);
                acquire.focus_process_id = Some(10);
                assert!(controller.reconcile_ordinary(acquire, now).unwrap());
                let mut handoff = temporary_decision(target, next);
                handoff.focus_process_id = Some(20);
                let switched = controller.reconcile_ordinary(handoff, now).unwrap();
                assert_eq!(switched, target != "first", "{first:?} to {next:?}");
                let plan = controller.temporary_plan.as_ref().unwrap();
                assert_eq!(plan.original_guid, "original");
                assert_eq!(plan.expected_guid, target);
                assert_eq!(plan.owner.state(), next);
                if next == ByFocus {
                    assert_eq!(plan.owner, TemporaryOwner::Focus(Some(20)));
                }
                assert!(controller
                    .reconcile_ordinary(restoration_observation(), now)
                    .unwrap());
                assert!(!controller.has_temporary_plan());
                assert_eq!(controller.platform.active, "original");
                let events = controller.platform.events.borrow();
                let writes: Vec<_> = events
                    .iter()
                    .filter_map(|event| event.strip_prefix("apply:"))
                    .collect();
                let expected: &[&str] = if target == "first" {
                    &["first", "original"]
                } else {
                    &["first", "second", "original"]
                };
                assert_eq!(writes, expected, "{first:?} to {next:?}");
            }
        }
    }
}

#[test]
fn running_app_handoffs_restore_the_plan_before_the_first_app_took_over() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(
            temporary_decision("first", DecisionState::ByRunningApp),
            now,
        )
        .unwrap();
    controller
        .reconcile_ordinary(
            temporary_decision("second", DecisionState::ByRunningApp),
            now,
        )
        .unwrap();
    assert!(controller.has_temporary_plan());
    assert!(!controller.has_focus_plan());
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert!(!controller.has_temporary_plan());
    assert_eq!(
        controller.status().decision_state,
        Some(DecisionState::ByRunningApp)
    );
}

#[test]
fn unavailable_app_observations_defer_release_even_after_focus_preemption() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(
            temporary_decision("running", DecisionState::ByRunningApp),
            now,
        )
        .unwrap();
    let mut unknown = restoration_observation();
    unknown.observation_hold = ObservationHold::AnyOwner;
    assert!(!controller.reconcile_ordinary(unknown.clone(), now).unwrap());
    assert_eq!(controller.platform.active, "running");
    assert!(controller.temporary_release_retry_delay().is_some());
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    assert!(!controller.reconcile_ordinary(unknown, now).unwrap());
    assert_eq!(controller.platform.active, "focused");
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn time_windows_share_a_baseline_across_focus_and_running_app_handoffs() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    for (target, state) in [
        ("scheduled", DecisionState::ByTime),
        ("running", DecisionState::ByRunningApp),
    ] {
        controller
            .reconcile_ordinary(temporary_decision(target, state), now)
            .unwrap();
    }
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    assert!(controller
        .reconcile_ordinary(
            temporary_decision("next window", DecisionState::ByTime),
            now
        )
        .unwrap());
    assert_eq!(controller.platform.active, "next window");
    assert!(!controller.status().restoring_previous);
    assert_eq!(
        controller.temporary_plan.as_ref().unwrap().original_guid,
        "original"
    );
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert!(controller.status().restoring_previous);
    assert_eq!(
        controller.status().decision_state,
        Some(DecisionState::ByTime)
    );
}

#[test]
fn cpu_and_activity_restore_only_after_known_release() {
    for state in [
        DecisionState::ByCpuLoad,
        DecisionState::ByActivityIdle,
        DecisionState::ByActivityActive,
    ] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(temporary_decision("temporary", state), now)
            .unwrap();
        let mut unknown = restoration_observation();
        unknown.observation_hold = ObservationHold::AnyOwner;
        assert!(!controller.reconcile_ordinary(unknown, now).unwrap());
        assert_eq!(controller.platform.active, "temporary");
        assert!(controller.temporary_release_retry_delay().is_some());
        assert!(controller
            .reconcile_ordinary(restoration_observation(), now)
            .unwrap());
        assert_eq!(controller.platform.active, "original");
        assert_eq!(controller.status().decision_state, Some(state));
    }
}

#[test]
fn ended_cpu_condition_under_focus_does_not_restore_the_stale_cpu_target() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(temporary_decision("cpu", DecisionState::ByCpuLoad), now)
        .unwrap();
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    let mut unknown = restoration_observation();
    unknown.observation_hold = ObservationHold::AnyOwner;
    assert!(!controller.reconcile_ordinary(unknown, now).unwrap());
    assert_eq!(controller.platform.active, "focused");
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn disabling_restoration_keeps_the_selected_plan_and_ordinary_safety_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(temporary_decision("scheduled", DecisionState::ByTime), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .reconcile_ordinary(decision(Some("persistent")), now)
        .is_err());
    assert!(controller.has_temporary_plan());
    assert!(controller.temporary_plan.is_none());
    controller.platform.failure = None;
    assert!(!controller
        .reconcile_ordinary(decision(Some("persistent")), now)
        .unwrap());
    assert!(!controller.has_temporary_plan());
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "persistent");
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn deferred_acquisition_keeps_the_episode_baseline_for_each_temporary_owner() {
    for state in [
        DecisionState::ByRunningApp,
        DecisionState::ByTime,
        DecisionState::ByCpuLoad,
        DecisionState::ByActivityIdle,
        DecisionState::ByActivityActive,
    ] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller.platform.failure = Some(FailurePoint::Commit);
        assert!(controller
            .reconcile_ordinary(temporary_decision("temporary", state), now)
            .is_err());
        assert!(controller.has_temporary_plan());
        assert!(controller.temporary_plan.is_none());
        controller.platform.failure = None;
        assert!(controller
            .reconcile_ordinary(restoration_observation(), now)
            .unwrap());
        assert_eq!(controller.platform.active, "original");
        assert!(!controller.has_temporary_plan());
        assert_eq!(controller.status().decision_state, Some(state));
    }
}

#[test]
fn focus_handoffs_restore_the_immediate_baseline_then_shutdown_restores_the_original() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller
        .reconcile_ordinary(focus_decision("first", 10), now)
        .unwrap();
    controller
        .reconcile_ordinary(focus_decision("second", 20), now)
        .unwrap();
    // Two focused apps may use the same plan without replacing the baseline.
    controller
        .reconcile_ordinary(focus_decision("second", 30), now)
        .unwrap();
    assert_eq!(
        controller.temporary_plan.as_ref().unwrap().owner,
        TemporaryOwner::Focus(Some(30))
    );

    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "ordinary");
    assert!(!controller.has_focus_plan());
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert_eq!(
        controller.status().decision_state,
        Some(DecisionState::ByFocus)
    );
    assert_eq!(controller.status().target_guid.as_deref(), Some("ordinary"));
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn focus_handoff_back_to_the_baseline_does_not_report_a_restore_on_blur() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller
        .reconcile_ordinary(focus_decision("original", 20), now)
        .unwrap();
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert!(!controller.has_focus_plan());
    assert!(controller.status().target_guid.is_none());
    assert!(controller.status().owner.is_none());
}

#[test]
fn disabling_restoration_after_no_match_or_unknown_data_does_not_restore() {
    for unknown in [false, true] {
        for pending_commit in [false, true] {
            let now = Instant::now();
            let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
            if pending_commit {
                controller.platform.failure = Some(FailurePoint::Commit);
            }
            assert_eq!(
                controller
                    .reconcile_ordinary(focus_decision("focused", 10), now)
                    .is_err(),
                pending_commit
            );
            let mut disabled = decision(None);
            if unknown {
                disabled.focus_process_id = Some(10);
                disabled.observation_hold = ObservationHold::AnyOwner;
            }
            if pending_commit {
                *controller.platform.resolution_failure.borrow_mut() = true;
                assert!(controller
                    .reconcile_ordinary(disabled.clone(), now)
                    .is_err());
                assert!(controller.has_temporary_plan());
                controller.platform.failure = None;
                *controller.platform.resolution_failure.borrow_mut() = false;
            }
            assert!(!controller.reconcile_ordinary(disabled, now).unwrap());
            assert_eq!(controller.platform.active, "focused");
            assert!(!controller.has_temporary_plan());
            assert!(controller.platform.pending.borrow().is_empty());
            assert_eq!(
                controller.ordinary_original_guid.as_deref(),
                Some("original")
            );
            // Re-enabling restoration cannot revive an abandoned episode.
            assert!(!controller
                .reconcile_ordinary(restoration_observation(), now)
                .unwrap());
            assert_eq!(controller.platform.active, "focused");
            controller.shutdown(now).unwrap();
            assert_eq!(controller.platform.active, "original");
        }
    }
}

#[test]
fn canceling_a_pending_return_survives_reenable_and_both_recovery_outcomes() {
    for at_previous in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(focus_decision("first", 10), now)
            .unwrap();
        if at_previous {
            controller.platform.apply_results = VecDeque::from([
                (true, Err("application failed after mutation".into())),
                (true, Err("compensation failed after mutation".into())),
            ]);
        } else {
            controller.platform.failure = Some(FailurePoint::Commit);
        }
        assert!(controller
            .reconcile_ordinary(focus_decision("second", 20), now)
            .is_err());
        *controller.platform.resolution_failure.borrow_mut() = true;
        controller.cancel_temporary_restoration();
        assert!(controller.temporary_plan.is_none());
        assert!(controller.has_temporary_plan());
        assert!(controller.temporary_release_retry_delay().is_some());
        assert!(controller
            .reconcile_ordinary(restoration_observation(), now)
            .is_err());
        assert_eq!(controller.platform.pending.borrow().len(), 1);
        controller.platform.failure = None;
        *controller.platform.resolution_failure.borrow_mut() = false;
        assert!(!controller
            .reconcile_ordinary(restoration_observation(), now)
            .unwrap());
        assert_eq!(
            controller.platform.active,
            if at_previous { "first" } else { "second" }
        );
        assert!(!controller.has_temporary_plan());
        assert!(controller.platform.pending.borrow().is_empty());
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "original");
    }
}

#[test]
fn an_already_selected_focus_plan_does_not_claim_a_restoration_baseline() {
    for changes_before_switch in [false, true] {
        let now = Instant::now();
        let initial = if changes_before_switch {
            "original"
        } else {
            "focused"
        };
        let mut controller = PowerPlanController::with_platform(FakePlatform::new(initial));
        if changes_before_switch {
            controller
                .platform
                .query_changes
                .extend([None, Some("focused".into())]);
        }
        assert!(!controller
            .reconcile_ordinary(focus_decision("focused", 10), now)
            .unwrap());
        assert!(!controller.has_focus_plan());
        assert!(controller.ordinary_original_guid.is_none());
        controller
            .reconcile_ordinary(restoration_observation(), now)
            .unwrap();
        assert_eq!(controller.platform.active, "focused");
        assert!(!controller
            .platform
            .events
            .borrow()
            .iter()
            .any(|event| event.starts_with("apply:")));
    }
}

#[test]
fn focus_hold_uses_the_owner_confirmed_by_pending_switch_readback() {
    use DecisionState::{ByFocus, ByTime};

    for (first, next) in [(ByTime, ByFocus), (ByFocus, ByTime)] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        let mut acquire = temporary_decision("first", first);
        acquire.focus_process_id = Some(10);
        controller.reconcile_ordinary(acquire, now).unwrap();
        controller.platform.failure = Some(FailurePoint::Commit);
        let mut pending = temporary_decision("next", next);
        pending.focus_process_id = Some(10);
        assert!(controller.reconcile_ordinary(pending, now).is_err());
        assert_eq!(
            controller.temporary_plan.as_ref().unwrap().owner.state(),
            first
        );

        controller.platform.failure = None;
        let unknown = focus_observation(ObservationHold::FocusUnlessChanged, Some(10));
        let restored = controller.reconcile_ordinary(unknown, now).unwrap();
        assert_eq!(restored, next == ByTime);
        assert_eq!(
            controller.platform.active,
            if restored { "original" } else { "next" }
        );
        assert_eq!(
            controller.temporary_release_retry_delay().is_some(),
            !restored
        );
        assert!(controller.platform.pending.borrow().is_empty());
    }
}

#[test]
fn unreadable_focus_defers_a_lower_priority_target_and_schedules_another_observation() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    assert!(controller.temporary_release_retry_delay().is_none());
    let mut unknown = focus_observation(ObservationHold::FocusUnlessChanged, Some(10));
    unknown.power_plan_guid = Some("scheduled".into());
    unknown.state = DecisionState::ByTime;
    assert!(!controller.reconcile_ordinary(unknown, now).unwrap());
    assert_eq!(controller.platform.active, "focused");
    let status = controller.status();
    assert_eq!(
        status.decision_state,
        Some(DecisionState::WaitingForObservation)
    );
    assert!(status.target_guid.is_none());
    assert_eq!(
        controller.temporary_release_retry_delay(),
        Some(Duration::from_secs(1))
    );
    controller
        .reconcile_ordinary(decision(Some("scheduled")), now)
        .unwrap();
    assert_eq!(controller.platform.active, "scheduled");
    assert!(!controller.has_focus_plan());
}

#[test]
fn focus_entry_rechecks_a_cached_target_and_captures_the_actual_previous_plan() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("focused")), now)
        .unwrap();
    controller.platform.active = "external".into();
    // Ordinary cache still says focused and its refresh deadline has not elapsed.
    assert!(controller
        .reconcile_ordinary(focus_decision("focused", 10), now + Duration::from_secs(1))
        .unwrap());
    assert_eq!(
        controller.temporary_plan.as_ref().unwrap().original_guid,
        "external"
    );
    assert_eq!(controller.platform.active, "focused");
    controller
        .reconcile_ordinary(restoration_observation(), now + Duration::from_secs(2))
        .unwrap();
    assert_eq!(controller.platform.active, "external");
    assert!(!controller.has_focus_plan());
    assert!(controller.ordinary_original_guid.is_none());
}

#[test]
fn selected_else_and_active_plans_preempt_restoration_until_they_yield() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    for (target, state) in [
        ("cpu-else", DecisionState::ByCpuLoad),
        ("active", DecisionState::ByActivityActive),
    ] {
        assert!(controller
            .reconcile_ordinary(temporary_decision(target, state), now)
            .unwrap());
        assert_eq!(controller.platform.active, target);
        assert_eq!(
            controller.temporary_plan.as_ref().unwrap().original_guid,
            "original"
        );
    }
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event == "apply:original"));
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert_eq!(
        controller.status().decision_state,
        Some(DecisionState::ByActivityActive)
    );
}

#[test]
fn uncertain_focus_samples_defer_but_known_nonmatches_and_stop_conditions_release() {
    let no_plan = DecisionState::NoPowerPlanSelected;
    let focus = ObservationHold::FocusUnlessChanged;
    let same = Some(10);
    let changed = Some(20);
    for (previous, current, hold, state, restore) in [
        (same, None, focus, no_plan, false),
        (None, changed, focus, no_plan, false),
        (same, same, focus, no_plan, false),
        (same, changed, focus, no_plan, true),
        (same, changed, ObservationHold::AnyOwner, no_plan, false),
        (same, same, ObservationHold::None, no_plan, true),
        (same, None, focus, DecisionState::Disabled, true),
        (same, None, focus, DecisionState::PausedWhilePluggedIn, true),
    ] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        let mut acquired = temporary_decision("focused", DecisionState::ByFocus);
        acquired.focus_process_id = previous;
        controller.reconcile_ordinary(acquired, now).unwrap();
        let mut observation = focus_observation(hold, current);
        observation.state = state;
        assert_eq!(
            controller.reconcile_ordinary(observation, now).unwrap(),
            restore
        );
        assert_eq!(
            controller.platform.active,
            if restore { "original" } else { "focused" }
        );
        assert_eq!(controller.has_focus_plan(), !restore);
    }
}

#[test]
fn external_plan_changes_before_or_during_focus_release_are_preserved() {
    for change_during_final_query in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(focus_decision("focused", 10), now)
            .unwrap();
        if change_during_final_query {
            controller
                .platform
                .query_changes
                .push_back(Some("external".into()));
        } else {
            controller.platform.active = "external".into();
            controller.refresh_active_plan(now).unwrap();
        }
        assert!(!controller
            .reconcile_ordinary(restoration_observation(), now)
            .unwrap());
        assert_eq!(controller.platform.active, "external");
        assert!(!controller.has_focus_plan());
        assert!(controller.ordinary_original_guid.is_none());
        assert!(controller.status().target_guid.is_none());
        assert!(controller.status().owner.is_none());
    }
}

#[test]
fn failed_focus_restore_retains_ownership_and_retries_after_the_interval() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Apply);
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .is_err());
    assert_eq!(controller.platform.active, "focused");
    assert!(controller.has_focus_plan());
    assert!(controller.temporary_release_retry_delay().is_some());
    let attempts = controller
        .platform
        .events
        .borrow()
        .iter()
        .filter(|event| *event == "apply:original")
        .count();
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now + SWITCH_RETRY_INTERVAL / 2)
        .unwrap());
    assert_eq!(
        controller
            .platform
            .events
            .borrow()
            .iter()
            .filter(|event| *event == "apply:original")
            .count(),
        attempts
    );
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now + SWITCH_RETRY_INTERVAL)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert!(!controller.has_focus_plan());
}

#[test]
fn uncertain_focus_activation_commits_the_baseline_before_releasing_it() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .is_err());
    assert!(controller.has_focus_plan());
    assert!(controller.temporary_plan.is_none());
    assert!(controller.temporary_release_retry_delay().is_some());
    controller.platform.failure = None;
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
    assert!(!controller.has_focus_plan());
    assert!(controller.uncertain_switch.is_none());
    assert!(controller.platform.pending.borrow().is_empty());
}

#[test]
fn uncertain_focus_release_preserves_the_older_ordinary_restoration_chain() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .is_err());
    assert_eq!(controller.platform.active, "ordinary");
    assert!(controller.has_focus_plan());
    controller.platform.failure = None;
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert!(!controller.has_focus_plan());
    assert_eq!(
        controller.ordinary_expected_guid.as_deref(),
        Some("ordinary")
    );
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn adaptive_ownership_defers_focus_restoration_until_released() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "adaptive-1");
    assert!(controller.has_focus_plan());
    controller.release_adaptive(now).unwrap();
    assert_eq!(controller.platform.active, "focused");
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn adaptive_ownership_discards_competing_ordinary_plans_until_next_decision() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let mut focused = focus_decision("focused", 10);
    focused.competing_modes.push(QualifiedPowerPlan {
        state: DecisionState::ByCpuLoad,
        rule_index: Some(0),
        target_guid: "original".into(),
        cpu_load_match: Some(ByCpuLoadMatch::MinimumHold),
    });
    controller.reconcile_ordinary(focused.clone(), now).unwrap();
    assert_eq!(controller.status().current_guid.as_deref(), Some("focused"));
    assert_eq!(controller.status().cpu_load_match, None);
    assert_eq!(controller.status().competing_modes, focused.competing_modes);

    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    assert_eq!(
        controller.status().owner,
        Some(PowerPlanOwner::AdaptiveProcessorPower)
    );
    assert!(controller.status().competing_modes.is_empty());

    controller.release_adaptive(now).unwrap();
    assert_eq!(controller.status().current_guid.as_deref(), Some("focused"));
    assert!(controller.status().competing_modes.is_empty());
    controller.reconcile_ordinary(focused.clone(), now).unwrap();
    assert_eq!(controller.status().competing_modes, focused.competing_modes);
}

#[test]
fn disabling_restoration_during_adaptive_ownership_abandons_the_old_episode() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    assert!(!controller.reconcile_ordinary(decision(None), now).unwrap());
    assert!(!controller.has_temporary_plan());
    assert_eq!(controller.platform.active, "adaptive-1");
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    controller.release_adaptive(now).unwrap();
    assert_eq!(controller.platform.active, "focused");
    assert!(!controller
        .reconcile_ordinary(restoration_observation(), now)
        .unwrap());
    assert_eq!(controller.platform.active, "focused");
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

fn cpu_load_settings() -> ByCpuLoadSettings {
    ByCpuLoadSettings {
        enabled: true,
        rules: vec![ByCpuLoadRule {
            comparison: CpuUsageComparison::AtOrAbove,
            threshold_percent: CpuLoadPercent::new(75).unwrap(),
            duration_seconds: 0,
            stability: Some(ByCpuLoadStability {
                exit_threshold_percent: CpuLoadPercent::new(65).unwrap(),
                exit_upper_threshold_percent: None,
                minimum_hold_seconds: 30,
            }),
            power_plan_guid: Some("managed".into()),
            ..ByCpuLoadRule::default()
        }],
    }
}

fn cpu_load_decision(candidate: &ByCpuLoadDecision) -> DecisionOutcome {
    DecisionOutcome {
        rule_index: Some(candidate.rule_index),
        power_plan_guid: Some(candidate.power_plan_guid.clone()),
        state: DecisionState::ByCpuLoad,
        reason: "test CPU load decision".into(),
        focus_process_id: None,
        restore_previous_plan: false,
        observation_hold: ObservationHold::None,
        cpu_load_match: Some(candidate.selection),
        competing_modes: Vec::new(),
    }
}

fn adaptive_request() -> AdaptivePowerPlanRequest {
    AdaptivePowerPlanRequest {
        profile: AdaptivePowerProfile::Responsive,
        baseline: ProcessorPowerValues::for_preset(crate::power::ProcessorPowerPreset::Balanced),
        has_efficiency_cores: false,
        background_pressure_profile: AdaptivePowerBoostValues::BACKGROUND_PRESSURE,
        focus_and_launch_profile: AdaptivePowerBoostValues::FOCUS_AND_LAUNCH,
        restraint_core_parking: None,
    }
}

#[test]
fn status_reports_failure_until_target_succeeds() {
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.last_decision = Some(decision(Some("plan")));
    assert!(!controller.status().apply_failed);
    controller.record_switch_failure("PLAN");
    assert!(controller.status().apply_failed);
    controller.clear_switch_failure("plan");
    assert!(!controller.status().apply_failed);
}

#[test]
fn different_target_requires_an_acknowledged_intent() {
    let mut platform = FakePlatform::new("original");
    assert!(switch_from_verified(&mut platform, "original".into(), "target", None).is_err());
    assert!(platform.events.borrow().is_empty());
}

#[test]
fn switch_orders_begin_apply_verify_and_commit() {
    let mut platform = FakePlatform::new("original");
    let events = Rc::clone(&platform.events);

    switch_active_verified(&mut platform, "target").unwrap();

    assert_eq!(
        events.borrow().as_slice(),
        [
            "query",
            "begin:original->target",
            "apply:target",
            "query",
            "commit"
        ]
    );
}

#[test]
fn verification_of_an_external_plan_preserves_it_and_cancels_the_attempt() {
    let mut platform = FakePlatform::new("original");
    platform.failure = Some(FailurePoint::Verify);
    let events = Rc::clone(&platform.events);

    assert!(switch_active_verified(&mut platform, "target").is_err());

    assert_eq!(platform.active, "external");
    assert_eq!(
        events.borrow().as_slice(),
        [
            "query",
            "begin:original->target",
            "apply:target",
            "query",
            "cancel"
        ]
    );
}

#[test]
fn application_failure_at_the_original_plan_cancels_without_another_setter() {
    let mut platform = FakePlatform::new("original");
    platform.failure = Some(FailurePoint::Apply);
    let events = Rc::clone(&platform.events);

    assert!(switch_active_verified(&mut platform, "target").is_err());

    assert_eq!(platform.active, "original");
    assert_eq!(
        events.borrow().as_slice(),
        [
            "query",
            "begin:original->target",
            "apply:target",
            "query",
            "cancel"
        ]
    );
}

#[test]
fn recovery_commit_failure_keeps_the_verified_target_for_the_helper() {
    let mut platform = FakePlatform::new("original");
    platform.failure = Some(FailurePoint::Commit);
    let events = Rc::clone(&platform.events);

    assert!(switch_active_verified(&mut platform, "target").is_err());

    assert_eq!(platform.active, "target");
    assert_eq!(
        platform.pending.borrow().as_slice(),
        [("original".to_owned(), "target".to_owned())]
    );
    assert_eq!(
        events.borrow().as_slice(),
        [
            "query",
            "begin:original->target",
            "apply:target",
            "query",
            "commit",
            "defer"
        ]
    );
}

#[test]
fn compensation_requires_readback_before_canceling_recovery() {
    let mut platform = FakePlatform::new("original");
    platform.query_failures.insert(2);
    platform.apply_results = VecDeque::from([(true, Ok(())), (true, Ok(()))]);
    assert!(switch_active_verified(&mut platform, "target").is_err());
    assert_eq!(platform.active, "original");
    assert_eq!(
        platform.events.borrow().as_slice(),
        [
            "query",
            "begin:original->target",
            "apply:target",
            "query",
            "query",
            "apply:original",
            "query",
            "cancel"
        ]
    );
    assert!(platform.journal.borrow().is_empty());
    assert!(platform.pending.borrow().is_empty());
}

#[test]
fn unapplied_or_unqueryable_compensation_keeps_the_recovery_edge() {
    for failed_readback in [false, true] {
        let mut platform = FakePlatform::new("original");
        platform.query_failures.insert(2);
        if failed_readback {
            platform.query_failures.insert(4);
        }
        platform.apply_results = VecDeque::from([(true, Ok(())), (false, Ok(()))]);
        assert!(switch_active_verified(&mut platform, "target").is_err());
        assert_eq!(platform.active, "target");
        assert_eq!(
            platform.pending.borrow().as_slice(),
            [("original".to_owned(), "target".to_owned())]
        );
        assert!(platform.journal.borrow().is_empty());
        assert!(!platform
            .events
            .borrow()
            .iter()
            .any(|event| event == "cancel"));
    }
}

#[test]
fn failed_commit_preserves_a_later_external_selection_and_forgets_the_chain() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    controller.platform.query_changes = VecDeque::from([None, None, Some("external".to_owned())]);
    let events_before = controller.platform.events.borrow().len();
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    assert_eq!(controller.platform.active, "second");
    controller.refresh_active_plan(now).unwrap();
    assert_eq!(controller.platform.active, "external");
    assert!(controller.ordinary_original_guid.is_none());
    assert!(controller.platform.journal.borrow().is_empty());
    assert!(controller.platform.pending.borrow().is_empty());
    assert_eq!(
        &controller.platform.events.borrow()[events_before..],
        [
            "query",
            "begin:first->second",
            "apply:second",
            "query",
            "commit",
            "defer",
            "query",
            "forget"
        ]
    );
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "external");
}

#[test]
fn rejected_commit_must_resolve_before_a_later_switch_can_begin() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    assert_eq!(controller.platform.active, "second");
    assert_eq!(controller.platform.journal.borrow().len(), 1);
    assert_eq!(controller.platform.pending.borrow().len(), 1);
    controller.platform.failure = None;
    *controller.platform.resolution_failure.borrow_mut() = true;
    let events_before = controller.platform.events.borrow().len();
    assert!(controller
        .switch_active_verified("third", TemporaryEffect::Preserve)
        .is_err());
    assert_eq!(
        &controller.platform.events.borrow()[events_before..],
        ["query", "resolve:true"]
    );
    assert_eq!(controller.platform.active, "second");
    *controller.platform.resolution_failure.borrow_mut() = false;
    let events_before = controller.platform.events.borrow().len();
    controller
        .reconcile_ordinary(decision(Some("third")), now)
        .unwrap();
    {
        let events = &controller.platform.events.borrow()[events_before..];
        assert!(
            events
                .iter()
                .position(|event| event == "resolve:true")
                .unwrap()
                < events
                    .iter()
                    .position(|event| event == "begin:second->third")
                    .unwrap()
        );
    }
    assert!(controller.platform.pending.borrow().is_empty());
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn selecting_the_previous_plan_after_a_failed_commit_relinquishes_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    controller.platform.active = "first".to_owned();
    controller.platform.failure = None;
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "first");
    assert!(controller.ordinary_original_guid.is_none());
    assert!(controller.platform.pending.borrow().is_empty());
    assert!(controller.platform.journal.borrow().is_empty());
}

#[test]
fn unresolved_switch_to_the_target_retains_the_first_ordinary_baseline() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    let query_count = controller.platform.query_count;
    controller.platform.query_failures.insert(query_count + 2);
    controller.platform.apply_results = VecDeque::from([(true, Ok(())), (false, Ok(()))]);
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    assert!(controller.uncertain_switch.is_some());
    assert_eq!(controller.platform.active, "second");
    controller.refresh_active_plan(now).unwrap();
    assert!(controller.uncertain_switch.is_none());
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert_eq!(controller.ordinary_expected_guid.as_deref(), Some("second"));
    assert_eq!(controller.platform.journal.borrow().len(), 2);
    assert!(controller.platform.pending.borrow().is_empty());
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn unresolved_switch_back_at_the_previous_plan_preserves_earlier_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller.platform.apply_results = VecDeque::from([
        (true, Err("application failed after mutation".to_owned())),
        (true, Err("compensation failed after mutation".to_owned())),
    ]);
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    assert!(controller.uncertain_switch.is_some());
    assert_eq!(controller.platform.active, "first");
    controller.refresh_active_plan(now).unwrap();
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert_eq!(controller.ordinary_expected_guid.as_deref(), Some("first"));
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn unresolved_external_switch_requires_an_acknowledged_forget_before_reuse() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    let query_count = controller.platform.query_count;
    controller
        .platform
        .query_failures
        .extend([query_count + 2, query_count + 3]);
    assert!(controller
        .switch_active_verified("second", TemporaryEffect::Preserve)
        .is_err());
    controller.platform.active = "external".to_owned();
    controller.platform.failure = Some(FailurePoint::Forget);
    assert!(controller.refresh_active_plan(now).is_err());
    assert!(controller.ownership_release_pending);
    assert_eq!(controller.current_guid(), Some("external"));
    assert_eq!(controller.platform.journal.borrow().len(), 1);
    assert_eq!(controller.platform.pending.borrow().len(), 1);
    controller.platform.active = "second".to_owned();
    controller.platform.failure = None;
    controller.shutdown(now).unwrap();
    assert!(!controller.ownership_release_pending);
    assert!(controller.platform.journal.borrow().is_empty());
    assert!(controller.ordinary_original_guid.is_none());
    assert_eq!(controller.platform.active, "second");
}

#[test]
fn unresolved_observation_or_acknowledgement_blocks_new_mutations_and_restoration() {
    for failed_query in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(decision(Some("first")), now)
            .unwrap();
        let query_count = controller.platform.query_count;
        controller
            .platform
            .query_failures
            .extend([query_count + 2, query_count + 3]);
        assert!(controller
            .switch_active_verified("second", TemporaryEffect::Preserve)
            .is_err());
        if failed_query {
            let next_query = controller.platform.query_count + 1;
            controller
                .platform
                .query_failures
                .extend(next_query..next_query + 4);
        } else {
            *controller.platform.resolution_failure.borrow_mut() = true;
        }
        let applications_before = controller
            .platform
            .events
            .borrow()
            .iter()
            .filter(|event| event.starts_with("apply:"))
            .count();
        assert!(controller
            .reconcile_ordinary(decision(Some("third")), now)
            .is_err());
        assert!(controller.shutdown(now).is_err());
        assert_eq!(controller.platform.active, "second");
        assert_eq!(
            controller.current_guid(),
            Some(if failed_query { "first" } else { "second" })
        );
        assert!(controller.uncertain_switch.is_some());
        assert_eq!(controller.platform.journal.borrow().len(), 1);
        assert_eq!(controller.platform.pending.borrow().len(), 1);
        assert_eq!(
            controller
                .platform
                .events
                .borrow()
                .iter()
                .filter(|event| event.starts_with("apply:"))
                .count(),
            applications_before
        );
        controller.platform.query_failures.clear();
        *controller.platform.resolution_failure.borrow_mut() = false;
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "original");
    }
}

#[test]
fn uncertain_adaptive_restoration_keeps_the_ordinary_baseline() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    let query_count = controller.platform.query_count;
    // Refresh, ownership checks before and after Begin, switch verification, compensation.
    controller
        .platform
        .query_failures
        .extend([query_count + 4, query_count + 5]);
    assert!(controller.release_adaptive(now).is_err());
    assert_eq!(controller.platform.active, "ordinary");
    assert!(controller.uncertain_switch.is_some());
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
    assert!(controller.adaptive_plan.is_none());
    assert!(!controller.platform.plans.contains("adaptive-1"));
}

#[test]
fn manual_switch_rebases_restoration_after_a_same_plan_no_op() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let automatic = || temporary_decision("automatic", DecisionState::ByTime);
    controller.reconcile_ordinary(automatic(), now).unwrap();

    controller.platform.events.borrow_mut().clear();
    assert!(!controller.switch_manual("AUTOMATIC", now).unwrap());
    assert!(controller.has_temporary_plan());
    assert_eq!(controller.platform.events.borrow().as_slice(), ["query"]);

    controller.platform.events.borrow_mut().clear();
    assert!(controller.switch_manual("manual", now).unwrap());
    assert!(!controller.has_temporary_plan());
    assert_eq!(controller.status().current_guid.as_deref(), Some("manual"));
    assert_eq!(controller.status().owner, None);
    assert_eq!(
        controller.platform.events.borrow().as_slice(),
        [
            "query",
            "begin:automatic->manual",
            "apply:manual",
            "query",
            "commit",
            "forget"
        ]
    );
    assert!(controller.platform.journal.borrow().is_empty());

    assert!(controller.reconcile_ordinary(automatic(), now).unwrap());
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "manual");
}

#[test]
fn failed_manual_switch_keeps_automatic_restoration() {
    for fail_readback in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(temporary_decision("automatic", DecisionState::ByTime), now)
            .unwrap();
        if fail_readback {
            controller
                .platform
                .query_failures
                .insert(controller.platform.query_count + 2);
        } else {
            controller.platform.failure = Some(FailurePoint::Apply);
        }

        assert!(controller.switch_manual("manual", now).is_err());
        assert_eq!(
            controller.status().current_guid.as_deref(),
            Some("automatic")
        );
        assert!(controller.has_temporary_plan());
        assert_eq!(controller.platform.journal.borrow().len(), 1);
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "original");
    }
}

#[test]
fn manual_switch_yields_to_adaptive_until_the_active_plan_changes() {
    for release_adaptive in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_adaptive(adaptive_request(), now)
            .unwrap();
        assert!(matches!(
            controller.switch_manual("ADAPTIVE-1", now),
            Err(ManualPowerPlanError::ManagedTarget)
        ));
        controller.platform.events.borrow_mut().clear();
        assert!(matches!(
            controller.switch_manual("manual", now),
            Err(ManualPowerPlanError::ManagedByAdaptive)
        ));
        assert_eq!(controller.platform.events.borrow().as_slice(), ["query"]);
        assert!(controller.adaptive_active());
        if release_adaptive {
            controller.release_adaptive(now).unwrap();
        } else {
            controller.platform.active = "external".to_owned();
        }

        assert!(controller.switch_manual("manual", now).unwrap());
        assert_eq!(controller.status().owner, None);
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "manual");
        assert!(!controller.platform.plans.contains("adaptive-1"));
    }
}

#[test]
fn failed_adaptive_release_keeps_manual_switch_locked_until_verified_restore() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Begin);

    assert!(controller.release_adaptive(now).is_err());
    assert_eq!(controller.platform.active, "adaptive-1");
    assert_eq!(
        controller.status().owner,
        Some(PowerPlanOwner::AdaptiveProcessorPower)
    );
    assert!(matches!(
        controller.switch_manual("manual", now),
        Err(ManualPowerPlanError::ManagedByAdaptive)
    ));

    controller.platform.failure = None;
    controller.release_adaptive(now).unwrap();
    assert_eq!(controller.platform.active, "ordinary");
    assert!(!controller.platform.plans.contains("adaptive-1"));
    assert!(controller.switch_manual("manual", now).unwrap());
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "manual");
}

#[test]
fn manual_switch_keeps_the_verified_plan_after_a_deferred_commit() {
    for retry in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(competing_focus_decision("automatic"), now)
            .unwrap();
        assert_eq!(controller.status().competing_modes.len(), 1);
        controller.platform.failure = Some(FailurePoint::Commit);

        assert!(matches!(
            controller.switch_manual("manual", now),
            Err(ManualPowerPlanError::ActiveRecoveryPending(_))
        ));
        assert_eq!(controller.platform.active, "manual");
        assert_eq!(controller.status().current_guid.as_deref(), Some("manual"));
        assert_eq!(controller.platform.pending.borrow().len(), 1);

        controller.platform.failure = None;
        if retry {
            controller.cancel_temporary_restoration();
            assert!(!controller.switch_manual("manual", now).unwrap());
            assert!(controller.ordinary_original_guid.is_none());
            let status = controller.status();
            assert_eq!(status.decision_state, Some(DecisionState::ByFocus));
            assert!(status.competing_modes.is_empty());
        }
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "manual");
        assert!(controller.platform.journal.borrow().is_empty());
        assert!(controller.platform.pending.borrow().is_empty());
    }
}

#[test]
fn manual_switch_requires_acknowledged_recovery_release() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.failure = Some(FailurePoint::Forget);

    assert!(matches!(
        controller.switch_manual("manual", now),
        Err(ManualPowerPlanError::ActiveRecoveryPending(_))
    ));
    assert!(controller.ownership_release_pending);
    assert_eq!(controller.status().current_guid.as_deref(), Some("manual"));
    assert_eq!(controller.platform.journal.borrow().len(), 1);
    assert!(matches!(
        controller.switch_manual("other", now),
        Err(ManualPowerPlanError::SwitchFailed(_))
    ));
    assert_eq!(controller.platform.active, "manual");

    controller.platform.failure = None;
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "manual");
    assert!(controller.platform.journal.borrow().is_empty());
}

#[test]
fn ordinary_owner_captures_first_baseline_and_releases_it() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));

    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller
        .reconcile_ordinary(
            decision(Some("second")),
            now + SWITCH_RETRY_INTERVAL + Duration::from_millis(1),
        )
        .unwrap();
    controller
        .shutdown(now + SWITCH_RETRY_INTERVAL * 2)
        .unwrap();

    assert_eq!(controller.platform.active, "original");
    let events = controller.platform.events.borrow();
    assert!(events.iter().any(|event| event == "begin:original->first"));
    assert!(events.iter().any(|event| event == "begin:first->second"));
    assert!(events.iter().any(|event| event == "begin:second->original"));
}

#[test]
fn unchanged_plan_confirms_only_the_reconciled_cpu_load_rule() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("managed"));
    let mut request = decision(Some("managed"));
    request.rule_index = Some(2);
    for (state, expected) in [
        (DecisionState::ByCpuLoad, Some(2)),
        (DecisionState::ByFocus, None),
        (DecisionState::ByRunningApp, None),
        (DecisionState::ByTime, None),
    ] {
        request.state = state;
        assert!(!controller.reconcile_ordinary(request.clone(), now).unwrap());
        assert_eq!(controller.cpu_load_rule_index(), expected);
    }
    controller.clear_ordinary_decision();
    assert_eq!(controller.cpu_load_rule_index(), None);
}

#[test]
fn ordinary_reconcile_reports_only_verified_switches() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));

    assert!(controller
        .reconcile_ordinary(decision(Some("target")), now)
        .unwrap());
    assert!(!controller
        .reconcile_ordinary(decision(Some("target")), now + Duration::from_secs(1))
        .unwrap());
}

#[test]
fn failed_active_plan_query_is_retried_before_using_the_cached_plan() {
    let start = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let mut qualified = competing_focus_decision("original");
    qualified.state = DecisionState::ByCpuLoad;
    qualified.cpu_load_match = Some(ByCpuLoadMatch::MinimumHold);
    qualified.restore_previous_plan = false;
    controller.reconcile_ordinary(qualified, start).unwrap();
    assert_eq!(controller.status().competing_modes.len(), 1);
    assert_eq!(
        controller.status().cpu_load_match,
        Some(ByCpuLoadMatch::MinimumHold)
    );
    controller.platform.active = "external".into();
    controller
        .platform
        .query_failures
        .insert(controller.platform.query_count + 1);
    let failed_at = start + ACTIVE_PLAN_REFRESH_INTERVAL;

    assert!(matches!(
        controller.refresh_active_plan_for_status(failed_at, false),
        Err(ActivePlanCheckError::Read(_))
    ));
    let status = controller.status();
    assert_eq!(
        status.active_plan_read_error.as_deref(),
        Some("injected active query failure")
    );
    assert_eq!(status.target_guid.as_deref(), Some("original"));
    assert!(status.competing_modes.is_empty());
    assert_eq!(status.cpu_load_match, None);
    controller
        .refresh_active_plan_for_status(failed_at + Duration::from_secs(1), false)
        .unwrap();

    let status = controller.status();
    assert_eq!(status.current_guid.as_deref(), Some("external"));
    assert!(status.active_plan_read_error.is_none());
    assert_eq!(controller.platform.query_count, 3);
}

#[test]
fn failed_restore_baseline_query_is_visible_for_same_and_different_targets() {
    for target in ["original", "target"] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .refresh_active_plan_for_status(now, false)
            .unwrap();
        controller.platform.query_failures.insert(2);

        assert!(controller
            .reconcile_ordinary(focus_decision(target, 10), now)
            .is_err());
        let status = controller.status();
        assert_eq!(status.current_guid.as_deref(), Some("original"));
        assert_eq!(status.target_guid.as_deref(), Some(target));
        assert!(!status.apply_failed);
        assert_eq!(
            status.active_plan_read_error.as_deref(),
            Some("injected active query failure")
        );
        assert!(controller.temporary_plan.is_none());
        assert!(controller.ordinary_original_guid.is_none());

        controller
            .refresh_active_plan_for_status(now, false)
            .unwrap();
        assert_eq!(controller.current_guid(), Some("original"));
        assert!(controller.status().active_plan_read_error.is_none());
        assert_eq!(
            *controller.platform.events.borrow(),
            ["query", "query", "query"]
        );
    }
}

#[test]
fn already_effective_cpu_plan_begins_hold_after_confirmation() {
    let start = Instant::now();
    let settings = cpu_load_settings();
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("MANAGED"));
    let candidate = scheduler
        .current_decision_at(&settings, Some(80.0), start)
        .unwrap();
    let confirmed_at = start + Duration::from_secs(20);

    assert!(!controller
        .reconcile_ordinary(cpu_load_decision(&candidate), confirmed_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        controller.status().current_guid.as_deref(),
        confirmed_at,
    );

    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(49))
        .is_some());
    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(50))
        .is_none());
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("apply:")));
}

#[test]
fn late_external_plan_read_cancels_cpu_load_retention() {
    for (usage, selection) in [
        (20.0, ByCpuLoadMatch::MinimumHold),
        (70.0, ByCpuLoadMatch::ReleaseThreshold),
    ] {
        for restore_previous_plan in [true, false] {
            let start = Instant::now();
            let settings = cpu_load_settings();
            let mut scheduler = ByCpuLoadScheduler::default();
            let mut controller = PowerPlanController::with_platform(FakePlatform::new("managed"));
            let primary = scheduler
                .current_decision_at(&settings, Some(80.0), start)
                .unwrap();
            let mut request = cpu_load_decision(&primary);
            request.restore_previous_plan = restore_previous_plan;
            assert!(!controller.reconcile_ordinary(request, start).unwrap());
            scheduler.confirm_applied_rule(
                Some(primary.rule_index),
                controller.current_guid(),
                start,
            );

            controller.platform.active = "external".into();
            let (evaluated_at, applied_at) = if restore_previous_plan {
                let now = start + Duration::from_secs(1);
                (now, now)
            } else {
                let deadline = start + ACTIVE_PLAN_REFRESH_INTERVAL;
                (deadline - Duration::from_millis(1), deadline)
            };
            controller.refresh_active_plan_if_due(evaluated_at).unwrap();
            scheduler.observe_active_plan(controller.current_guid());
            let retained = scheduler
                .current_decision_at(&settings, Some(usage), evaluated_at)
                .unwrap();
            assert_eq!(retained.selection, selection);
            let mut request = cpu_load_decision(&retained);
            request.restore_previous_plan = restore_previous_plan;
            controller.platform.events.borrow_mut().clear();

            assert!(!controller.reconcile_ordinary(request, applied_at).unwrap());
            assert_eq!(controller.current_guid(), Some("external"));
            assert_eq!(controller.cpu_load_rule_index(), None);
            assert_eq!(controller.status().cpu_load_match, None);
            assert_eq!(controller.platform.events.borrow().as_slice(), ["query"]);
        }
    }
}

#[test]
fn failed_and_delayed_cpu_plan_switches_do_not_begin_a_hold() {
    let start = Instant::now();
    let settings = cpu_load_settings();
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller.platform.failure = Some(FailurePoint::Begin);
    let candidate = scheduler
        .current_decision_at(&settings, Some(80.0), start)
        .unwrap();

    assert!(controller
        .reconcile_ordinary(cpu_load_decision(&candidate), start)
        .is_err());
    scheduler.confirm_applied_rule(None, None, start);
    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(1))
        .is_none());

    controller.platform.failure = None;
    let retry_at = start + Duration::from_secs(2);
    let candidate = scheduler
        .current_decision_at(&settings, Some(80.0), retry_at)
        .unwrap();
    assert!(!controller
        .reconcile_ordinary(cpu_load_decision(&candidate), retry_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        controller.status().current_guid.as_deref(),
        retry_at,
    );
    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(3))
        .is_none());

    let applied_at = start + SWITCH_RETRY_INTERVAL;
    let candidate = scheduler
        .current_decision_at(&settings, Some(80.0), applied_at)
        .unwrap();
    assert!(controller
        .reconcile_ordinary(cpu_load_decision(&candidate), applied_at)
        .unwrap());
    scheduler.confirm_applied_rule(
        Some(candidate.rule_index),
        controller.status().current_guid.as_deref(),
        applied_at,
    );
    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), applied_at + Duration::from_secs(1))
        .is_some());
}

#[test]
fn higher_priority_same_plan_handoff_restarts_cpu_rule_hold() {
    for state in [DecisionState::ByFocus, DecisionState::ByRunningApp] {
        let start = Instant::now();
        let settings = cpu_load_settings();
        let mut scheduler = ByCpuLoadScheduler::default();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        let candidate = scheduler
            .current_decision_at(&settings, Some(80.0), start)
            .unwrap();
        controller
            .reconcile_ordinary(cpu_load_decision(&candidate), start)
            .unwrap();
        scheduler.confirm_applied_rule(Some(0), controller.status().current_guid.as_deref(), start);

        let preempted_at = start + Duration::from_secs(1);
        let mut higher_priority = decision(Some("managed"));
        higher_priority.state = state;
        assert!(!controller
            .reconcile_ordinary(higher_priority, preempted_at)
            .unwrap());
        scheduler.confirm_applied_rule(
            None,
            controller.status().current_guid.as_deref(),
            preempted_at,
        );
        assert!(scheduler
            .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(2))
            .is_none());

        let resumed_at = start + Duration::from_secs(20);
        let candidate = scheduler
            .current_decision_at(&settings, Some(80.0), resumed_at)
            .unwrap();
        assert!(!controller
            .reconcile_ordinary(cpu_load_decision(&candidate), resumed_at)
            .unwrap());
        scheduler.confirm_applied_rule(
            Some(candidate.rule_index),
            controller.status().current_guid.as_deref(),
            resumed_at,
        );
        assert!(scheduler
            .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(49))
            .is_some());
        assert!(scheduler
            .current_decision_at(&settings, Some(20.0), start + Duration::from_secs(50))
            .is_none());
    }
}

#[test]
fn observing_external_plan_releases_cpu_hold_before_proposing_a_plan() {
    let start = Instant::now();
    let settings = cpu_load_settings();
    let mut scheduler = ByCpuLoadScheduler::default();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let candidate = scheduler
        .current_decision_at(&settings, Some(80.0), start)
        .unwrap();
    controller
        .reconcile_ordinary(cpu_load_decision(&candidate), start)
        .unwrap();
    assert_eq!(
        controller.status().cpu_load_match,
        Some(ByCpuLoadMatch::Condition)
    );
    scheduler.confirm_applied_rule(Some(0), controller.status().current_guid.as_deref(), start);
    let retained_at = start + Duration::from_secs(1);
    let retained = scheduler
        .current_decision_at(&settings, Some(70.0), retained_at)
        .unwrap();
    controller
        .reconcile_ordinary(cpu_load_decision(&retained), retained_at)
        .unwrap();
    assert_eq!(
        controller.status().cpu_load_match,
        Some(ByCpuLoadMatch::ReleaseThreshold)
    );
    controller.platform.active = "external".into();
    let observed_at = start + ACTIVE_PLAN_REFRESH_INTERVAL;

    controller.refresh_active_plan_if_due(observed_at).unwrap();
    assert_eq!(controller.status().cpu_load_match, None);
    scheduler.observe_active_plan(controller.status().current_guid.as_deref());
    assert!(scheduler
        .current_decision_at(&settings, Some(20.0), observed_at)
        .is_none());
    assert!(!controller
        .reconcile_ordinary(decision(None), observed_at)
        .unwrap());
    assert_eq!(controller.platform.active, "external");
    assert!(controller.platform.journal.borrow().is_empty());
}

#[test]
fn external_change_breaks_the_old_restore_chain() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("managed")), now)
        .unwrap();
    controller.platform.active = "external".to_owned();

    controller
        .refresh_active_plan(now + Duration::from_secs(1))
        .unwrap();
    controller.shutdown(now + Duration::from_secs(2)).unwrap();

    assert_eq!(controller.platform.active, "external");
    assert!(controller.platform.journal.borrow().is_empty());
}

#[test]
fn returning_to_a_relinquished_plan_does_not_resurrect_recovery_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("managed")), now)
        .unwrap();
    assert!(!controller.platform.journal.borrow().is_empty());
    controller.platform.active = "external".into();
    controller.refresh_active_plan(now).unwrap();
    controller.platform.active = "managed".into();
    controller.shutdown(now).unwrap();

    assert_eq!(controller.platform.active, "managed");
    assert!(controller.platform.journal.borrow().is_empty());
}

#[test]
fn external_change_before_the_final_restoration_query_is_preserved() {
    for adaptive in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(decision(Some("managed")), now)
            .unwrap();
        if adaptive {
            controller
                .reconcile_adaptive(adaptive_request(), now)
                .unwrap();
        }
        controller.platform.events.borrow_mut().clear();
        controller.platform.query_changes = VecDeque::from([None, Some("external".into())]);

        if adaptive {
            controller.release_adaptive(now).unwrap();
            assert!(controller.adaptive_plan.is_none());
            assert!(!controller.platform.plans.contains("adaptive-1"));
        } else {
            controller.restore_ordinary(now).unwrap();
        }

        assert_eq!(controller.platform.active, "external");
        assert!(controller.platform.journal.borrow().is_empty());
        assert!(controller.ordinary_original_guid.is_none());
        assert!(!controller
            .platform
            .events
            .borrow()
            .iter()
            .any(|event| event.starts_with("apply:")));
    }
}

#[test]
fn external_change_during_restore_begin_cancels_before_forgetting_the_chain() {
    for (adaptive, external) in [(false, "external"), (true, "managed")] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(decision(Some("managed")), now)
            .unwrap();
        if adaptive {
            controller
                .reconcile_adaptive(adaptive_request(), now)
                .unwrap();
        }
        controller.platform.events.borrow_mut().clear();
        controller.platform.change_on_begin = Some(external.into());
        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, external);
        assert_eq!(controller.current_guid.as_deref(), Some(external));
        assert!(controller.ordinary_original_guid.is_none());
        assert!(controller.adaptive_plan.is_none());
        assert!(controller.platform.pending.borrow().is_empty());
        assert!(controller.platform.journal.borrow().is_empty());
        let events = controller.platform.events.borrow();
        assert!(events.windows(2).any(|pair| pair == ["cancel", "forget"]));
        assert!(!events.iter().any(|event| event.starts_with("apply:")));
    }
}

#[test]
fn previous_plan_release_keeps_external_selection_when_forget_needs_retry() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(focus_decision("focused", 10), now)
        .unwrap();
    controller.platform.change_on_begin = Some("external".into());
    controller.platform.failure = Some(FailurePoint::Forget);
    controller.platform.events.borrow_mut().clear();
    assert!(controller
        .reconcile_ordinary(restoration_observation(), now)
        .is_err());
    assert!(controller.ownership_release_pending);
    assert!(controller.platform.pending.borrow().is_empty());
    controller.platform.failure = None;
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "external");
    assert!(!controller.has_temporary_plan());
    assert!(controller.platform.journal.borrow().is_empty());
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("apply:")));
}

#[test]
fn unreadable_plan_after_restore_begin_cancels_without_losing_the_baseline() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("managed")), now)
        .unwrap();
    controller.platform.events.borrow_mut().clear();
    controller
        .platform
        .query_failures
        .insert(controller.platform.query_count + 3);
    assert!(controller.restore_ordinary(now).is_err());
    assert_eq!(controller.platform.active, "managed");
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert!(controller.platform.pending.borrow().is_empty());
    assert_eq!(
        controller.platform.events.borrow().as_slice(),
        [
            "query",
            "query",
            "begin:managed->original",
            "query",
            "cancel"
        ]
    );
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn failed_relinquishment_keeps_ownership_and_blocks_replacement_until_acknowledged() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("managed")), now)
        .unwrap();
    controller.platform.active = "external".into();
    controller.platform.failure = Some(FailurePoint::Forget);
    controller.platform.events.borrow_mut().clear();

    assert!(controller
        .reconcile_ordinary(decision(Some("replacement")), now)
        .is_err());
    assert!(controller.ownership_release_pending);
    assert_eq!(controller.current_guid(), Some("external"));
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("original")
    );
    assert_eq!(controller.platform.journal.borrow().len(), 1);
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("begin:") || event.starts_with("apply:")));

    // A return to the previous value still requires acknowledgement of the observed break.
    controller.platform.active = "managed".into();
    controller.platform.failure = None;
    controller.platform.events.borrow_mut().clear();
    controller
        .reconcile_ordinary(decision(Some("replacement")), now)
        .unwrap();
    assert!(!controller.ownership_release_pending);
    assert_eq!(
        controller.ordinary_original_guid.as_deref(),
        Some("managed")
    );
    assert_eq!(
        controller.platform.journal.borrow().as_slice(),
        [("managed".to_owned(), "replacement".to_owned())]
    );
    let events = controller.platform.events.borrow();
    assert!(
        events.iter().position(|event| event == "forget").unwrap()
            < events
                .iter()
                .position(|event| event == "begin:managed->replacement")
                .unwrap()
    );
}

#[test]
fn external_change_immediately_before_a_new_rule_target_rebases_clean_restore() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("first")), now)
        .unwrap();
    controller.platform.active = "external".to_owned();

    controller
        .reconcile_ordinary(decision(Some("second")), now + Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        controller.platform.journal.borrow().as_slice(),
        [("external".to_owned(), "second".to_owned())]
    );
    controller.shutdown(now + Duration::from_secs(2)).unwrap();

    assert_eq!(controller.platform.active, "external");
}

#[test]
fn adaptive_setup_rebases_to_an_external_plan_before_taking_ownership() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.active = "external".to_owned();

    controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .unwrap();
    controller
        .release_adaptive(now + Duration::from_secs(2))
        .unwrap();
    controller.shutdown(now + Duration::from_secs(3)).unwrap();

    assert_eq!(controller.platform.active, "external");
}

#[test]
fn adaptive_activation_captures_an_external_change_after_duplication() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.query_changes = VecDeque::from([None, Some("external".into())]);

    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    assert_eq!(
        controller.platform.journal.borrow().as_slice(),
        [("external".to_owned(), "adaptive-1".to_owned())]
    );
    controller.release_adaptive(now).unwrap();
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "external");
}

#[test]
fn helper_exit_restores_only_verified_owned_schemes() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Begin);
    assert!(controller.shutdown(now).is_err());
    assert_eq!(controller.platform.active, "ordinary");

    controller.platform.failure = None;
    controller.platform.helper_exited = true;
    controller.shutdown(now).unwrap();
    assert_eq!(controller.platform.active, "original");
    controller.platform.events.borrow_mut().clear();
    assert!(controller.switch_manual("manual", now).is_err());
    assert!(controller
        .reconcile_ordinary(decision(Some("new-ordinary")), now)
        .is_err());
    assert!(controller
        .reconcile_adaptive(adaptive_request(), now)
        .is_err());
    assert_eq!(controller.platform.active, "original");
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("apply:") || event.starts_with("duplicate:")));
}

#[test]
fn helper_exit_keeps_verified_adaptive_and_ordinary_baselines_across_retries() {
    for unreadable in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(decision(Some("ordinary")), now)
            .unwrap();
        controller
            .reconcile_adaptive(adaptive_request(), now)
            .unwrap();
        controller.platform.helper_exited = true;
        if unreadable {
            controller
                .platform
                .query_failures
                .insert(controller.platform.query_count + 4);
            assert!(controller.release_adaptive(now).is_err());
            assert_eq!(controller.platform.active, "ordinary");
        } else {
            controller.platform.apply_results.push_back((false, Ok(())));
            assert!(controller.shutdown(now).is_err());
            assert_eq!(controller.platform.active, "adaptive-1");
        }
        assert_eq!(
            controller.ordinary_original_guid.as_deref(),
            Some("original")
        );
        controller.platform.events.borrow_mut().clear();

        controller.shutdown(now).unwrap();
        assert_eq!(controller.platform.active, "original");
        assert!(!controller.platform.plans.contains("adaptive-1"));
        let events = controller.platform.events.borrow();
        let applications = events
            .iter()
            .filter(|event| event.starts_with("apply:"))
            .collect::<Vec<_>>();
        assert_eq!(
            applications,
            if unreadable {
                vec!["apply:original"]
            } else {
                vec!["apply:ordinary", "apply:original"]
            }
        );
    }
}

#[test]
fn helper_exit_never_restores_a_superseded_or_unacknowledged_chain() {
    for after_setter in [false, true] {
        let now = Instant::now();
        let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
        controller
            .reconcile_ordinary(decision(Some("ordinary")), now)
            .unwrap();
        controller.platform.helper_exited = true;
        if after_setter {
            controller.platform.failure = Some(FailurePoint::Verify);
        } else {
            controller.platform.query_changes =
                VecDeque::from([None, None, Some("external".into())]);
        }
        assert_eq!(controller.restore_ordinary(now).is_err(), after_setter);
        assert_eq!(controller.platform.active, "external");
        controller.platform.active = "ordinary".to_owned();
        controller.platform.events.borrow_mut().clear();
        assert_eq!(controller.shutdown(now).is_err(), after_setter);
        assert_eq!(controller.platform.active, "ordinary");
        assert!(!controller
            .platform
            .events
            .borrow()
            .iter()
            .any(|event| event.starts_with("apply:")));
    }

    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Commit);
    assert!(controller
        .reconcile_ordinary(decision(Some("unacknowledged")), now)
        .is_err());
    controller.platform.helper_exited = true;
    *controller.platform.resolution_failure.borrow_mut() = true;
    controller.platform.events.borrow_mut().clear();
    assert!(controller.shutdown(now).is_err());
    assert_eq!(controller.platform.active, "unacknowledged");
    assert!(!controller
        .platform
        .events
        .borrow()
        .iter()
        .any(|event| event.starts_with("apply:")));
}

#[test]
fn adaptive_owner_restores_ordinary_target_before_original_baseline() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_ordinary(decision(Some("ordinary")), now)
        .unwrap();
    controller
        .reconcile_adaptive(adaptive_request(), now + Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        controller.status().owner,
        Some(PowerPlanOwner::AdaptiveProcessorPower)
    );

    controller
        .release_adaptive(now + Duration::from_secs(2))
        .unwrap();
    assert_eq!(controller.platform.active, "ordinary");
    controller.shutdown(now + Duration::from_secs(3)).unwrap();
    assert_eq!(controller.platform.active, "original");
}

#[test]
fn adaptive_boost_tuning_reconfigures_the_active_profile() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let mut request = adaptive_request();
    request.profile = AdaptivePowerProfile::BackgroundPressure;
    controller.reconcile_adaptive(request, now).unwrap();
    controller.platform.events.borrow_mut().clear();

    request.background_pressure_profile.ac_policy = 70;
    controller
        .reconcile_adaptive(request, now + Duration::from_secs(1))
        .unwrap();

    assert_eq!(
        controller.platform.events.borrow().as_slice(),
        ["configure:adaptive-1"]
    );
}

#[test]
fn failed_adaptive_cleanup_remains_retryable() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    controller
        .reconcile_adaptive(adaptive_request(), now)
        .unwrap();
    controller.platform.failure = Some(FailurePoint::Delete);

    assert!(controller
        .release_adaptive(now + Duration::from_secs(1))
        .is_err());
    assert!(controller.adaptive_plan.is_some());
    controller.platform.failure = None;
    controller
        .release_adaptive(now + Duration::from_secs(2))
        .unwrap();
    assert!(controller.adaptive_plan.is_none());
}

#[test]
fn begin_failure_blocks_power_plan_mutation() {
    let mut platform = FakePlatform::new("original");
    platform.failure = Some(FailurePoint::Begin);

    assert!(switch_active_verified(&mut platform, "target").is_err());
    assert_eq!(platform.active, "original");
    assert!(!platform
        .events
        .borrow()
        .iter()
        .any(|event| event == "apply:target"));
}

#[test]
fn repeated_switch_failures_are_suppressed_case_insensitively() {
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));

    controller.record_switch_failure("PLAN-GUID");
    controller.record_switch_failure("plan-guid");
    assert!(!controller.is_switch_suppressed("plan-guid"));

    controller.record_switch_failure("plan-guid");
    assert!(controller.is_switch_suppressed("plan-guid"));

    controller.clear_switch_failure("PLAN-GUID");
    assert!(!controller.is_switch_suppressed("plan-guid"));
}

#[test]
fn adaptive_setup_error_preserves_cleanup_failure() {
    assert_eq!(
            adaptive_plan_setup_error(
                "Applying the adaptive plan failed.".to_owned(),
                Err("Deleting the adaptive plan failed.".to_owned()),
            ),
            "Applying the adaptive plan failed. Adaptive plan cleanup also failed: Deleting the adaptive plan failed."
        );
}
#[test]
fn partial_processor_write_invalidates_cache_and_repairs_previous_values() {
    let now = Instant::now();
    let mut controller = PowerPlanController::with_platform(FakePlatform::new("original"));
    let mut request = adaptive_request();
    request.profile = AdaptivePowerProfile::BackgroundPressure;
    controller.reconcile_adaptive(request, now).unwrap();
    let original = controller.platform.processor_values.unwrap();
    let mut changed = request;
    changed.background_pressure_profile.ac_policy = 70;
    controller.platform.fail_partial_processor_write = true;
    assert!(controller.reconcile_adaptive(changed, now).is_err());
    assert_ne!(controller.platform.processor_values, Some(original));
    controller.platform.events.borrow_mut().clear();
    controller.reconcile_adaptive(request, now).unwrap();
    assert_eq!(controller.platform.processor_values, Some(original));
    assert_eq!(
        controller.platform.events.borrow().as_slice(),
        ["configure:adaptive-1"]
    );
    controller.platform.events.borrow_mut().clear();
    controller.reconcile_adaptive(request, now).unwrap();
    assert!(controller.platform.events.borrow().is_empty());
}
