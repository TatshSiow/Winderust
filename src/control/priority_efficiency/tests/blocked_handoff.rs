use super::*;
use FakeEvent::{Power, Priority};

pub(crate) struct BlockedHandoffFixture(PriorityEfficiencyController<FakePlatform>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoffFailure {
    IdentityUnavailable,
    OpenDenied,
    PriorityRead,
    PriorityRecheck,
    SetterRejected,
    ExternalDrift,
    Compensated,
}

impl HandoffFailure {
    fn priority_begins(self) -> usize {
        match self {
            Self::IdentityUnavailable | Self::OpenDenied | Self::PriorityRead => 1,
            _ => 2,
        }
    }

    fn pending_events(self) -> Vec<FakeEvent> {
        let mut events = Vec::new();
        if self == Self::Compensated {
            events.extend([
                Priority(7, ABOVE_NORMAL_PRIORITY_CLASS),
                Priority(7, IDLE_PRIORITY_CLASS),
            ]);
        }
        events.push(Power(7, baseline_power()));
        events
    }

    fn baseline(failure: Option<Self>) -> u32 {
        if failure == Some(Self::ExternalDrift) {
            HIGH_PRIORITY_CLASS
        } else {
            NORMAL_PRIORITY_CLASS
        }
    }

    fn pending_opens(self, preserve: bool) -> &'static [bool] {
        // Local-only replacement, optional restoration and exit check, then power restoration.
        match (preserve, self) {
            (false, _) => &[false, true],
            (true, Self::PriorityRecheck) => &[false, true, true, true],
            (true, _) => &[false, true, true],
        }
    }
}

impl BlockedHandoffFixture {
    pub(crate) fn new() -> Self {
        let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
        let mut sibling = platform.processes[&7].clone();
        sibling.identity.id = 8;
        sibling.identity.creation_time = 2;
        platform.processes.insert(8, sibling);
        Self(PriorityEfficiencyController::with_platform(platform))
    }

    pub(crate) fn controller(
        &mut self,
    ) -> &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform> {
        &mut self.0
    }

    pub(crate) fn block(&mut self) {
        self.0.platform.events.clear();
        self.0.platform.recovery_blocked = true;
    }

    pub(crate) fn shadowed_siblings(&mut self, deny_once_for: Option<u32>) {
        let c = &mut self.0;
        for process in c.platform.processes.values() {
            assert_eq!(process.priority, IDLE_PRIORITY_CLASS);
            assert_eq!(
                c.managed_priorities[&process.identity].owner,
                ControlOwner::EfficiencyMode
            );
            assert_eq!(
                c.priority_claims[&ControlOwner::ProcessPriority][&process.identity.key()].priority,
                PriorityClassValue::BelowNormal
            );
        }
        c.platform.events.clear();
        c.platform.open_sessions.clear();
        c.platform.priority_begins = 0;
        c.platform.deny_once_for = deny_once_for;
    }

    pub(crate) fn sibling_pending(&self, denied: u32, sibling: u32) -> Instant {
        let c = &self.0;
        assert_eq!(self.priority_writes(), [(sibling, NORMAL_PRIORITY_CLASS)]);
        assert!(c.platform.deny_once_for.is_none());
        assert_eq!(c.platform.priority_begins, 1);
        assert_eq!(
            c.platform
                .open_sessions
                .iter()
                .filter(|&&cross| !cross)
                .count(),
            1
        );
        assert_eq!(c.platform.open_sessions.len(), 4);
        assert_eq!(c.platform.processes[&denied].priority, IDLE_PRIORITY_CLASS);
        assert_eq!(
            c.platform.processes[&sibling].priority,
            NORMAL_PRIORITY_CLASS
        );
        for pid in [denied, sibling] {
            assert!(c.platform.events.contains(&Power(pid, baseline_power())));
        }
        assert_eq!(c.platform.events.len(), 3);
        assert!(c.managed_power.is_empty() && c.priority_claims.is_empty());
        assert_eq!(c.managed_priorities.len(), 1);
        let entry = &c.managed_priorities[&c.platform.processes[&denied].identity];
        assert_eq!(entry.owner, ControlOwner::EfficiencyMode);
        assert_eq!(entry.baseline, NORMAL_PRIORITY_CLASS);
        assert!(entry.ownership == PropertyOwnership::Verified);
        let mut pending = c.efficiency_mode_release_failures();
        let failure = pending.next().unwrap();
        assert_eq!(failure.process_id, denied);
        assert!(matches!(
            failure.error,
            ProcessControlError::AccessDenied(_)
        ));
        assert!(pending.next().is_none());
        c.release_retry_at.unwrap()
    }

    fn priority_writes(&self) -> Vec<(u32, u32)> {
        self.0
            .platform
            .events
            .iter()
            .filter_map(|event| match *event {
                Priority(pid, class) => Some((pid, class)),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn siblings_restored(&mut self, denied: u32, sibling: u32) {
        assert_eq!(
            self.priority_writes(),
            [
                (sibling, NORMAL_PRIORITY_CLASS),
                (denied, NORMAL_PRIORITY_CLASS)
            ]
        );
        self.assert_siblings_at_baseline();
        let c = &mut self.0;
        assert_eq!(c.platform.open_sessions.len(), 5);
        assert_eq!(c.platform.open_sessions.last(), Some(&true));
        assert_eq!(c.platform.priority_begins, 2);
        c.platform.events.clear();
        c.platform.open_sessions.clear();
        c.platform.priority_begins = 0;
    }

    pub(crate) fn assert_siblings_at_baseline(&self) {
        let c = &self.0;
        for pid in [7, 8] {
            let process = &c.platform.processes[&pid];
            assert_eq!(process.priority, NORMAL_PRIORITY_CLASS);
            assert_eq!(process.power, baseline_power());
        }
        assert!(!c.has_managed_state());
        assert!(c.priority_claims.is_empty() && c.power_claims.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
    }

    pub(crate) fn assert_authorized_siblings(&self, first: u32, sibling: u32) {
        let c = &self.0;
        assert_eq!(
            self.priority_writes(),
            [
                (first, ABOVE_NORMAL_PRIORITY_CLASS),
                (sibling, ABOVE_NORMAL_PRIORITY_CLASS)
            ]
        );
        assert_eq!(c.platform.priority_begins, 2);
        assert_eq!(
            c.platform
                .open_sessions
                .iter()
                .filter(|&&cross| !cross)
                .count(),
            2
        );
        for pid in [first, sibling] {
            let process = &c.platform.processes[&pid];
            assert_eq!(process.priority, ABOVE_NORMAL_PRIORITY_CLASS);
            assert_eq!(process.power, baseline_power());
            let entry = &c.managed_priorities[&process.identity];
            assert_eq!(entry.owner, ControlOwner::ProcessPriority);
            assert_eq!(entry.baseline, NORMAL_PRIORITY_CLASS);
            assert_eq!(entry.expected, ABOVE_NORMAL_PRIORITY_CLASS);
            assert!(entry.ownership == PropertyOwnership::Verified);
        }
    }

    pub(crate) fn assert_only_sibling_changed(&self, priority: PriorityClassValue) {
        let c = &self.0;
        let sibling = &c.platform.processes[&8];
        assert_eq!(self.priority_writes(), [(8, priority.raw())]);
        assert_eq!(sibling.priority, priority.raw());
        assert_eq!(
            c.effective_priority_claim(&sibling.identity.key())
                .unwrap()
                .priority,
            priority
        );
        assert_eq!(
            c.managed_priorities[&sibling.identity].owner,
            ControlOwner::ProcessPriority
        );
        assert_eq!(c.platform.processes[&7].priority, IDLE_PRIORITY_CLASS);
    }

    pub(crate) fn assert_pending(&self) -> Instant {
        let c = &self.0;
        assert!(c.platform.events.is_empty());
        assert!(c.effective_priority_claim(&target(7, 1).key()).is_none());
        let sibling = &c.platform.processes[&8].identity;
        assert_eq!(
            c.effective_priority_claim(&sibling.key()).unwrap().priority,
            PriorityClassValue::BelowNormal
        );
        assert_eq!(c.efficiency_mode_release_failures().count(), 4);
        assert!(c
            .efficiency_mode_release_failures()
            .all(|failure| failure.error.is_mutation_recovery_blocked()));
        assert!(c.process_priority_release_failures().next().is_none());
        c.release_retry_at.unwrap()
    }

    pub(crate) fn confirm_helper_exit(&mut self) {
        self.0.platform.recovery_helper_exited = true;
    }

    pub(crate) fn assert_only_unclaimed_priority_restored(&self) {
        assert_eq!(self.0.platform.events, [Priority(7, NORMAL_PRIORITY_CLASS)]);
        assert_eq!(self.0.platform.processes[&8].priority, IDLE_PRIORITY_CLASS);
        assert_eq!(self.0.managed_power.len(), 2);
        assert_eq!(self.0.efficiency_mode_release_failures().count(), 3);
    }

    pub(crate) fn resume_journal(&mut self) {
        self.0.platform.recovery_blocked = false;
    }

    pub(crate) fn assert_resumed(&self) {
        let c = &self.0;
        assert_eq!(
            c.platform.events,
            [
                Priority(8, ABOVE_NORMAL_PRIORITY_CLASS),
                Priority(7, NORMAL_PRIORITY_CLASS),
                Power(7, baseline_power()),
                Power(8, baseline_power()),
            ]
        );
        let owned = &c.managed_priorities[&c.platform.processes[&8].identity];
        assert_eq!(owned.owner, ControlOwner::ProcessPriority);
        assert_eq!(owned.baseline, NORMAL_PRIORITY_CLASS);
        assert_eq!(owned.expected, ABOVE_NORMAL_PRIORITY_CLASS);
        assert_eq!(c.managed_priorities.len(), 1);
        assert!(c.managed_power.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
    }

    pub(crate) fn assert_shadowed(&mut self) {
        let c = &mut self.0;
        let process = &c.platform.processes[&7];
        assert_eq!(
            c.priority_claims[&ControlOwner::ProcessPriority][&process.identity.key()].priority,
            PriorityClassValue::BelowNormal
        );
        assert_eq!(
            c.managed_priorities[&process.identity].owner,
            ControlOwner::EfficiencyMode
        );
        assert_eq!(process.priority, IDLE_PRIORITY_CLASS);
        let throttled = baseline_power().with_efficiency_enabled(true);
        assert_eq!(process.power, throttled);
        assert_eq!(
            c.platform.events,
            [Power(7, throttled), Priority(7, IDLE_PRIORITY_CLASS)]
        );
        c.platform.events.clear();
        c.platform.open_sessions.clear();
    }

    pub(crate) fn fail_handoff(&mut self, failure: HandoffFailure, preserve: bool) {
        let platform = &mut self.0.platform;
        let errors = match failure {
            HandoffFailure::IdentityUnavailable => &mut platform.unavailable_identity,
            HandoffFailure::OpenDenied => &mut platform.denied_opens,
            HandoffFailure::PriorityRead | HandoffFailure::PriorityRecheck => {
                &mut platform.priority_query_failures
            }
            HandoffFailure::SetterRejected => {
                platform.fail_next_priority_apply = true;
                return;
            }
            HandoffFailure::ExternalDrift => {
                platform.priority_drift_on_begin = Some(HIGH_PRIORITY_CLASS);
                return;
            }
            HandoffFailure::Compensated => {
                platform.fail_after_priority_write = true;
                return;
            }
        };
        if preserve {
            // The first open and read must succeed before the controller elects to preserve.
            errors.push_back(false);
        }
        if failure == HandoffFailure::PriorityRecheck {
            errors.push_back(false);
        }
        errors.push_back(true);
    }

    pub(crate) fn assert_handoff_pending(
        &self,
        failure: HandoffFailure,
        preserve: bool,
    ) -> Instant {
        let c = &self.0;
        let process = &c.platform.processes[&7];
        if failure == HandoffFailure::ExternalDrift {
            assert_eq!(process.priority, HIGH_PRIORITY_CLASS);
            assert!(c.managed_priorities.is_empty());
            assert_eq!(c.platform.relinquished_intents.get(), 1);
        } else {
            let owned = &c.managed_priorities[&process.identity];
            assert_eq!(owned.owner, ControlOwner::EfficiencyMode);
            assert_eq!(owned.baseline, NORMAL_PRIORITY_CLASS);
            assert_eq!(owned.expected, IDLE_PRIORITY_CLASS);
            assert!(owned.ownership == PropertyOwnership::Verified);
            assert_eq!(process.priority, IDLE_PRIORITY_CLASS);
            assert_eq!(c.platform.relinquished_intents.get(), 0);
        }
        assert_eq!(c.platform.priority_begins, failure.priority_begins());
        assert!(!c.platform.fail_next_priority_apply && !c.platform.fail_after_priority_write);
        assert!(c.platform.priority_query_failures.is_empty());
        assert_eq!(c.platform.retained_intents.get(), 0);
        assert_eq!(c.platform.open_sessions, failure.pending_opens(preserve));
        assert_eq!(c.platform.events, failure.pending_events());
        let error = &c.efficiency_mode_release_failures().next().unwrap().error;
        assert!(matches!(
            (failure, error),
            (
                HandoffFailure::IdentityUnavailable,
                ProcessControlError::IdentityUnavailable(_)
            ) | (
                HandoffFailure::OpenDenied,
                ProcessControlError::AccessDenied(_)
            ) | (
                HandoffFailure::PriorityRead
                    | HandoffFailure::PriorityRecheck
                    | HandoffFailure::SetterRejected
                    | HandoffFailure::ExternalDrift
                    | HandoffFailure::Compensated,
                ProcessControlError::Failed(_)
            )
        ));
        c.release_retry_at.unwrap()
    }

    pub(crate) fn assert_handoff_released(&mut self, failure: HandoffFailure, preserve: bool) {
        let c = &mut self.0;
        let restores = failure != HandoffFailure::ExternalDrift;
        let mut expected = failure.pending_events();
        if restores {
            expected.push(Priority(7, NORMAL_PRIORITY_CLASS));
            assert_eq!(c.platform.open_sessions.pop(), Some(true));
        }
        assert_eq!(c.platform.events, expected);
        assert_eq!(
            c.platform.processes[&7].priority,
            HandoffFailure::baseline(Some(failure))
        );
        assert_eq!(c.platform.open_sessions, failure.pending_opens(preserve));
        assert_eq!(
            c.platform.priority_begins,
            failure.priority_begins() + usize::from(restores)
        );
        assert!(!c.has_managed_state());
        assert!(c.priority_claims.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
        c.platform.events.clear();
        c.platform.open_sessions.clear();
        c.platform.priority_begins = 0;
    }

    pub(crate) fn assert_baseline_preserved(&mut self) {
        let c = &mut self.0;
        assert_eq!(c.platform.open_sessions, [false]);
        assert_eq!(c.platform.processes[&7].priority, NORMAL_PRIORITY_CLASS);
        assert_eq!(c.platform.priority_begins, 0);
        assert!(c.platform.events.is_empty());
        assert!(!c.has_managed_state());
        c.platform.open_sessions.clear();
    }

    pub(crate) fn assert_handed_off(&mut self, failure: Option<HandoffFailure>) {
        let c = &mut self.0;
        let process = &c.platform.processes[&7];
        assert_eq!(process.priority, ABOVE_NORMAL_PRIORITY_CLASS);
        assert_eq!(process.power, baseline_power());
        assert!(c.managed_power.is_empty() && c.power_claims.is_empty());
        let owned = &c.managed_priorities[&process.identity];
        assert_eq!(owned.owner, ControlOwner::ProcessPriority);
        assert_eq!(owned.baseline, HandoffFailure::baseline(failure));
        assert_eq!(owned.expected, ABOVE_NORMAL_PRIORITY_CLASS);
        assert!(owned.ownership == PropertyOwnership::Verified);
        if failure.is_some() {
            assert_eq!(c.platform.open_sessions, [false]);
            assert_eq!(
                c.platform.events,
                [Priority(7, ABOVE_NORMAL_PRIORITY_CLASS)]
            );
        } else {
            assert_eq!(c.platform.open_sessions, [false, true]);
            assert_eq!(
                c.platform.events,
                [
                    Priority(7, ABOVE_NORMAL_PRIORITY_CLASS),
                    Power(7, baseline_power())
                ]
            );
        }
        assert_eq!(
            c.platform.priority_begins,
            if failure.is_some() { 1 } else { 2 }
        );
        c.platform.events.clear();
        c.platform.open_sessions.clear();
    }

    pub(crate) fn assert_restored(&self, failure: Option<HandoffFailure>) {
        let c = &self.0;
        let baseline = HandoffFailure::baseline(failure);
        assert_eq!(c.platform.processes[&7].priority, baseline);
        assert_eq!(c.platform.processes[&7].power, baseline_power());
        assert!(!c.has_managed_state());
        assert!(c.priority_claims.is_empty() && c.power_claims.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
        assert_eq!(c.platform.open_sessions, [true]);
        assert_eq!(c.platform.events, [Priority(7, baseline)]);
    }
}
